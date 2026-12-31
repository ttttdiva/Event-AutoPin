//! Event AutoPin GPUI ルートビュー・入力制御・バックグラウンド画像読み込み。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::theme::rgb;
use eap_core::reprocess_history::ReprocessState;
use eap_core::row_theme::PRIORITY_OPTIONS;
use gpui::{
    App, Bounds, Context, Entity, FocusHandle, Focusable, IntoElement, KeyBinding, MouseButton,
    MouseDownEvent, Pixels, Render, ScrollHandle, Window, actions, div, point, prelude::*, px,
    relative,
};

use crate::features::anchored_offset;

use crate::image_cache::{DecodedImage, ImageEntry, ImageStore, decode_to_render_image};
use crate::state::{
    ActiveTab, AppState, CircleFilter, ContextMenuAction, ContextMenuItem, ContextMenuState,
    EventSortOrder, MapMode, PriorityDropdownState, ViewerImage,
};
use crate::text_input::{self, TextInput, TextInputEvent};
use crate::theme::{
    ACCENT, BG_BASE, BG_COMPLETED, BG_ELEVATED, BG_HOVER, BG_OVERLAY_BACKDROP, BG_SELECTED,
    BG_SURFACE, BORDER_STRONG, BORDER_SUBTLE, DANGER, FONT_UI, PROGRESS_TRACK, SUCCESS, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn, btn_danger, btn_primary,
};
use crate::views;

actions!(
    eap_app,
    [
        SaveEvent,
        CloseOverlay,
        ReloadAll,
        ViewerPrev,
        ViewerNext,
        Tab1,
        Tab2,
        Tab3,
        Tab4,
        Tab5,
        Tab6,
        NextTab,
        PrevTab,
        FocusNext,
        FocusPrev,
        RunPipeline,
        CirclePrev,
        CircleNext,
        ToggleCircleExpand,
        RenameSelectedEvent,
        DeleteSelectedEvent,
        PriorityPick1,
        PriorityPick2,
        PriorityPick3,
        PriorityPick4,
    ]
);

/// 画像ビューアの倍率の操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomChange {
    In,
    Out,
    Reset,
}

pub fn bind_app_keys(cx: &mut App) {
    text_input::bind_keys(cx);
    cx.bind_keys([
        KeyBinding::new("ctrl-s", SaveEvent, None),
        KeyBinding::new("escape", CloseOverlay, None),
        KeyBinding::new("f5", ReloadAll, None),
        // 文字入力は "EapTextInput" の文脈で ←→・Delete・Enter を使うため、以下は入力欄外で働く。
        KeyBinding::new("left", ViewerPrev, None),
        KeyBinding::new("right", ViewerNext, None),
        KeyBinding::new("up", CirclePrev, None),
        KeyBinding::new("down", CircleNext, None),
        KeyBinding::new("enter", ToggleCircleExpand, None),
        KeyBinding::new("delete", DeleteSelectedEvent, None),
        // グローバルショートカット（TextInput フォーカス中でも有効）
        KeyBinding::new("alt-1", Tab1, None),
        KeyBinding::new("alt-2", Tab2, None),
        KeyBinding::new("alt-3", Tab3, None),
        KeyBinding::new("alt-4", Tab4, None),
        KeyBinding::new("alt-5", Tab5, None),
        KeyBinding::new("alt-6", Tab6, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrev, None),
        KeyBinding::new("ctrl-enter", RunPipeline, None),
        KeyBinding::new("f2", RenameSelectedEvent, None),
        // 優先度色ドロップダウン表示中のみ 1〜4 で即決定
        KeyBinding::new("1", PriorityPick1, Some("PriorityDropdown")),
        KeyBinding::new("2", PriorityPick2, Some("PriorityDropdown")),
        KeyBinding::new("3", PriorityPick3, Some("PriorityDropdown")),
        KeyBinding::new("4", PriorityPick4, Some("PriorityDropdown")),
    ]);
}

pub struct EventAutoPinApp {
    pub focus_handle: FocusHandle,
    pub state: AppState,
    pub images: ImageStore,
    pub catalog_ui: crate::catalog_ui::CatalogUi,
    pub last_map_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    pub sidebar_collapsed: bool,
    pub log_drawer_expanded: bool,
    pub editing_sidebar_event: Option<usize>,
    pub show_new_event_form: bool,
    pub show_add_circle_form: bool,
    pub show_event_meta_form: bool,
    confirm_discard_reload: bool,
    autosave_generation: u64,
    pub autosave_pending: bool,
    syncing_inputs: bool,
    pub worker_concurrency: usize,

    // 入力フィールド（GPUI Entity<TextInput>）
    pub event_search_input: Entity<TextInput>,
    pub circle_search_input: Entity<TextInput>,
    pub history_search_input: Entity<TextInput>,
    pub map_circle_search_input: Entity<TextInput>,
    pub map_pin_add_search_input: Entity<TextInput>,
    pub sidebar_edit_name: Entity<TextInput>,
    pub sidebar_edit_date: Entity<TextInput>,
    pub sidebar_edit_venue: Entity<TextInput>,

    // 新規イベント作成 / イベント情報編集
    pub new_event_name: Entity<TextInput>,
    pub new_event_date: Entity<TextInput>,
    pub new_event_venue: Entity<TextInput>,
    pub new_event_url: Entity<TextInput>,
    pub edit_event_name: Entity<TextInput>,
    pub edit_event_date: Entity<TextInput>,
    pub edit_event_venue: Entity<TextInput>,
    pub edit_event_url: Entity<TextInput>,
    pub edit_event_memo: Entity<TextInput>,

    // サークル編集 / 追加
    pub circle_name_input: Entity<TextInput>,
    pub circle_penname_input: Entity<TextInput>,
    pub circle_space_input: Entity<TextInput>,
    pub circle_hall_input: Entity<TextInput>,
    pub circle_twitter_input: Entity<TextInput>,
    pub circle_website_input: Entity<TextInput>,
    pub circle_memo_input: Entity<TextInput>,
    /// circle_master のジャンル（サークル名ごと。Enter か「ジャンル保存」で保存）。
    pub circle_genre_input: Entity<TextInput>,
    /// 画像ビューアの本体のスクロール位置（拡大縮小で表示の中心を保つために使う）。
    pub circle_extra: views::circles::GridFields,
    pub image_paste: crate::image_paste::ImagePaste,
    sidebar_scroll: ScrollHandle,
    pub circle_scroll: gpui::UniformListScrollHandle,
    pub settings_scroll: ScrollHandle,
    pub settings_form: views::settings::SettingsForm,
    pub(crate) crawl_ui: views::queue::CrawlUi,
    sort_open: bool,
    sort_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    zoom_index: usize,
    pub viewer_scroll: ScrollHandle,
    /// マップキャンバスのスクロール位置（サイドバー選択時のパン等に使う）。
    pub map_scroll: ScrollHandle,
    /// サイト解析プレビューへの修正指示。
    pub preview_feedback_input: Entity<TextInput>,
    pub add_circle_name: Entity<TextInput>,
    pub add_circle_penname: Entity<TextInput>,
    pub add_circle_space: Entity<TextInput>,

    // 頒布物の編集（選択中の 1 件）・追加・X URL再処理
    pub item_edit_name: Entity<TextInput>,
    pub item_edit_price: Entity<TextInput>,
    pub item_edit_type: Entity<TextInput>,
    pub item_edit_description: Entity<TextInput>,
    pub new_item_name: Entity<TextInput>,
    pub new_item_price: Entity<TextInput>,
    pub new_item_type: Entity<TextInput>,
    pub reprocess_url_input: Entity<TextInput>,
    pub reprocess_image_input: Entity<TextInput>,

    // 巡回・解析フォーム（収集・解析キュー画面）
    pub crawl_url_input: Entity<TextInput>,
    pub crawl_output_input: Entity<TextInput>,
    pub crawl_date_input: Entity<TextInput>,
    pub crawl_days_before_input: Entity<TextInput>,
    pub crawl_days_after_input: Entity<TextInput>,
    /// 巡回フォームの既定値を入れたイベントのフォルダ名。同じイベントの間は入力を上書きしない。
    crawl_bound_dir: Option<String>,

    // モバイル配布
    pub dist_file_input: Entity<TextInput>,

    // 設定画面
    pub cfg_python_input: Entity<TextInput>,
    pub cfg_timeout_input: Entity<TextInput>,
    pub cfg_ocr_mode_input: Entity<TextInput>,
    pub cfg_ocr_model_input: Entity<TextInput>,
    pub cfg_yaml_patch_input: Entity<TextInput>,
    pub cfg_foam_input: Entity<TextInput>,
    pub env_openai_input: Entity<TextInput>,
    pub env_gemini_input: Entity<TextInput>,
    pub env_anthropic_input: Entity<TextInput>,
    pub env_xai_input: Entity<TextInput>,
    /// role ごとの主・予備のモデル入力（`eap_core::llm_settings::ROLES` の順）。
    pub role_model_inputs: Vec<(Entity<TextInput>, Entity<TextInput>)>,
    pub event_monitor_input: Entity<TextInput>,
}

impl Focusable for EventAutoPinApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventAutoPinApp {
    pub fn new(project_root: PathBuf, cx: &mut Context<Self>) -> Self {
        Self::with_state(AppState::load(project_root), cx)
    }

    pub fn with_state(state: AppState, cx: &mut Context<Self>) -> Self {
        let event_search_input = cx.new(|cx| TextInput::new("イベントを絞り込み...", cx));
        let circle_search_input =
            cx.new(|cx| TextInput::new("サークル名・作家・スペース・頒布物で検索...", cx));
        let history_search_input =
            cx.new(|cx| TextInput::new("例: ことのはしまい / ひなぎく書房", cx).large());
        let map_circle_search_input = cx.new(|cx| TextInput::new("検索...", cx));
        let map_pin_add_search_input = cx.new(|cx| TextInput::new("未配置サークルを検索...", cx));
        let sidebar_edit_name = cx.new(|cx| TextInput::new("イベント名", cx));
        let sidebar_edit_date = cx.new(|cx| TextInput::new("開催日 (YYYY-MM-DD)", cx));
        let sidebar_edit_venue = cx.new(|cx| TextInput::new("会場", cx));

        // 検索入力変更時に再描画・履歴検索は Enter で即実行
        cx.subscribe(&event_search_input, |_this, _, _ev: &TextInputEvent, cx| {
            cx.notify();
        })
        .detach();
        cx.subscribe(
            &circle_search_input,
            |_this, _, _ev: &TextInputEvent, cx| {
                cx.notify();
            },
        )
        .detach();
        cx.subscribe(
            &map_circle_search_input,
            |_this, _, _ev: &TextInputEvent, cx| {
                cx.notify();
            },
        )
        .detach();
        cx.subscribe(
            &map_pin_add_search_input,
            |_this, _, _ev: &TextInputEvent, cx| {
                cx.notify();
            },
        )
        .detach();
        cx.subscribe(&history_search_input, |this, _, ev: &TextInputEvent, cx| {
            if let TextInputEvent::Submitted(query) = ev {
                this.state.expanded_history_keys.clear();
                this.state.run_history_search(query);
                cx.notify();
            }
        })
        .detach();

        let new_event_name = cx.new(|cx| TextInput::new("イベント名（必須）", cx));
        let new_event_date = cx.new(|cx| TextInput::new("開催日 (YYYY-MM-DD)", cx));
        let new_event_venue = cx.new(|cx| TextInput::new("会場", cx));
        let new_event_url = cx.new(|cx| TextInput::new("公式 URL", cx));

        let edit_event_name = cx.new(|cx| TextInput::new("イベント名", cx));
        let edit_event_date = cx.new(|cx| TextInput::new("YYYY-MM-DD", cx));
        let edit_event_venue = cx.new(|cx| TextInput::new("会場", cx));
        let edit_event_url = cx.new(|cx| TextInput::new("公式 URL", cx));
        let edit_event_memo = cx.new(|cx| TextInput::new("メモ", cx));

        let circle_name_input = cx.new(|cx| TextInput::new("サークル名", cx));
        let circle_penname_input = cx.new(|cx| TextInput::new("ペンネーム", cx));
        let circle_space_input = cx.new(|cx| TextInput::new("スペース (例: A-01)", cx));
        let circle_hall_input = cx.new(|cx| TextInput::new("ホール", cx));
        let circle_twitter_input = cx.new(|cx| TextInput::new("X / Twitter URL", cx));
        let circle_website_input = cx.new(|cx| TextInput::new("Web / Pixiv URL", cx));
        let circle_memo_input = cx.new(|cx| TextInput::new("メモ・投稿URLなど", cx));
        let circle_genre_input =
            cx.new(|cx| TextInput::new("ジャンル（サークルマスターへ保存）", cx));
        let preview_feedback_input =
            cx.new(|cx| TextInput::new("修正指示（例: 日付の列を開催日として読んで）", cx));

        let add_circle_name = cx.new(|cx| TextInput::new("サークル名（必須）", cx));
        let add_circle_penname = cx.new(|cx| TextInput::new("ペンネーム", cx));
        let add_circle_space = cx.new(|cx| TextInput::new("スペース", cx));

        let item_edit_name = cx.new(|cx| TextInput::new("頒布物名", cx));
        let item_edit_price = cx.new(|cx| TextInput::new("価格 (円・空欄は未定)", cx));
        let item_edit_type = cx.new(|cx| TextInput::new("種別 (新刊/グッズ等)", cx));
        let item_edit_description = cx.new(|cx| TextInput::new("メモ", cx));
        let new_item_name = cx.new(|cx| TextInput::new("頒布物名", cx));
        let new_item_price = cx.new(|cx| TextInput::new("価格 (円)", cx));
        let new_item_type = cx.new(|cx| TextInput::new("種別 (新刊/グッズ等)", cx));

        let reprocess_url_input = cx.new(|cx| TextInput::new("https://x.com/.../status/...", cx));
        let reprocess_image_input =
            cx.new(|cx| TextInput::new("おしながき画像パス (例: items/xxx.jpg)", cx));

        let crawl_url_input =
            cx.new(|cx| TextInput::new("巡回対象URL（複数は空白かカンマ区切り）", cx));
        let crawl_output_input =
            cx.new(|cx| TextInput::new("出力先（events 内のイベントフォルダ）", cx));
        let crawl_date_input = cx.new(|cx| TextInput::new("開催日 YYYY-MM-DD", cx));
        let crawl_days_before_input = cx.new(|cx| TextInput::new("前日数", cx));
        let crawl_days_after_input = cx.new(|cx| TextInput::new("後日数", cx));
        // 入力のたびに入力チェックの表示を更新する。
        for input in [
            &crawl_url_input,
            &crawl_output_input,
            &crawl_date_input,
            &crawl_days_before_input,
            &crawl_days_after_input,
        ] {
            cx.subscribe(input, |_this, _, _ev: &TextInputEvent, cx| cx.notify())
                .detach();
        }

        let apk_default = state
            .find_apk_candidate()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dist_file_input =
            cx.new(|cx| TextInput::new("配布する APK / ZIP パス", cx).with_value(apk_default));

        let settings_form = views::settings::SettingsForm::new(&state.desktop_config, cx);
        let cfg_python_input = cx.new(|cx| {
            TextInput::new("python / py", cx).with_value(state.desktop_config.python_exe.clone())
        });
        let cfg_timeout_input = cx.new(|cx| {
            TextInput::new("タイムアウト (ms)", cx)
                .with_value(state.desktop_config.timeout_ms.to_string())
        });
        let cfg_ocr_mode_input = cx.new(|cx| {
            TextInput::new("auto / off / on", cx)
                .with_value(state.desktop_config.unlimited_ocr_mode.clone())
        });
        let cfg_ocr_model_input = cx.new(|cx| {
            TextInput::new("baidu/Unlimited-OCR", cx)
                .with_value(state.desktop_config.unlimited_ocr_model.clone())
        });
        let cfg_yaml_patch_input =
            cx.new(|cx| TextInput::new("YAML 追記/更新パッチ (例: days_before: 14)", cx));
        let cfg_foam_input = cx.new(|cx| {
            TextInput::new("<path-to-inbox>", cx).with_value(state.desktop_config.foam_dir.clone())
        });

        let env_openai_input = cx.new(|cx| {
            TextInput::new("sk-...", cx)
                .masked(true)
                .with_value(state.env_keys.openai_api_key.clone())
        });
        let env_gemini_input = cx.new(|cx| {
            TextInput::new("AIza...", cx)
                .masked(true)
                .with_value(state.env_keys.gemini_api_key.clone())
        });
        let env_anthropic_input = cx.new(|cx| {
            TextInput::new("sk-ant-...", cx)
                .masked(true)
                .with_value(state.env_keys.anthropic_api_key.clone())
        });
        let env_xai_input = cx.new(|cx| {
            TextInput::new("xai-...", cx)
                .masked(true)
                .with_value(state.env_keys.xai_api_key.clone())
        });

        let role_model_inputs = (0..eap_core::llm_settings::ROLES.len())
            .map(|index| {
                let draft = state.settings.roles.get(index);
                let primary = draft.map(|d| d.primary.model.clone()).unwrap_or_default();
                let fallback = draft.map(|d| d.fallback.model.clone()).unwrap_or_default();
                (
                    cx.new(|cx| {
                        TextInput::new("モデル名（例: gpt-5.6-luna）", cx).with_value(primary)
                    }),
                    cx.new(|cx| TextInput::new("予備のモデル名", cx).with_value(fallback)),
                )
            })
            .collect();
        let event_monitor_input = cx.new(|cx| {
            TextInput::new("EventMonitor のフォルダ（絶対パス。空欄で連携なし）", cx)
                .with_value(state.settings.event_monitor_saved.clone())
        });

        let mut app = Self {
            focus_handle: cx.focus_handle(),
            state,
            images: ImageStore::new(256),
            catalog_ui: crate::catalog_ui::CatalogUi::default(),
            last_map_bounds: Arc::new(Mutex::new(None)),
            sidebar_collapsed: false,
            log_drawer_expanded: false,
            editing_sidebar_event: None,
            show_new_event_form: false,
            show_add_circle_form: false,
            show_event_meta_form: false,
            confirm_discard_reload: false,
            autosave_generation: 0,
            autosave_pending: false,
            syncing_inputs: false,
            worker_concurrency: 2,
            event_search_input,
            circle_search_input,
            history_search_input,
            map_circle_search_input,
            map_pin_add_search_input,
            sidebar_edit_name,
            sidebar_edit_date,
            sidebar_edit_venue,
            new_event_name,
            new_event_date,
            new_event_venue,
            new_event_url,
            edit_event_name,
            edit_event_date,
            edit_event_venue,
            edit_event_url,
            edit_event_memo,
            circle_name_input,
            circle_penname_input,
            circle_space_input,
            circle_hall_input,
            circle_twitter_input,
            circle_website_input,
            circle_memo_input,
            circle_genre_input,
            circle_extra: views::circles::GridFields::new(cx),
            image_paste: Default::default(),
            sidebar_scroll: ScrollHandle::new(),
            circle_scroll: Default::default(),
            settings_scroll: ScrollHandle::new(),
            settings_form,
            crawl_ui: Default::default(),
            sort_open: false,
            sort_bounds: Default::default(),
            zoom_index: 7,
            viewer_scroll: ScrollHandle::new(),
            map_scroll: ScrollHandle::new(),
            preview_feedback_input,
            add_circle_name,
            add_circle_penname,
            add_circle_space,
            item_edit_name,
            item_edit_price,
            item_edit_type,
            item_edit_description,
            new_item_name,
            new_item_price,
            new_item_type,
            reprocess_url_input,
            reprocess_image_input,
            crawl_url_input,
            crawl_output_input,
            crawl_date_input,
            crawl_days_before_input,
            crawl_days_after_input,
            crawl_bound_dir: None,
            dist_file_input,
            cfg_python_input,
            cfg_timeout_input,
            cfg_ocr_mode_input,
            cfg_ocr_model_input,
            cfg_yaml_patch_input,
            cfg_foam_input,
            env_openai_input,
            env_gemini_input,
            env_anthropic_input,
            env_xai_input,
            role_model_inputs,
            event_monitor_input,
        };
        app.circle_extra.subscribe(cx);
        views::circles::configure_inputs(&app, cx);
        cx.subscribe(
            &app.circle_genre_input,
            |this, _, ev: &TextInputEvent, cx| {
                if let TextInputEvent::Submitted(_) = ev {
                    this.save_genre_from_input(cx);
                }
            },
        )
        .detach();
        for input in [
            &app.circle_name_input,
            &app.circle_penname_input,
            &app.circle_space_input,
            &app.circle_hall_input,
            &app.circle_twitter_input,
            &app.circle_website_input,
            &app.circle_memo_input,
        ] {
            cx.subscribe(input, |this, _, ev: &TextInputEvent, cx| {
                if matches!(ev, TextInputEvent::Changed(_)) && !this.syncing_inputs {
                    this.apply_circle_inputs_autosave(cx);
                }
            })
            .detach();
        }
        for input in [
            &app.item_edit_name,
            &app.item_edit_price,
            &app.item_edit_type,
            &app.item_edit_description,
        ] {
            cx.subscribe(input, |this, _, ev: &TextInputEvent, cx| {
                if matches!(ev, TextInputEvent::Changed(_)) && !this.syncing_inputs {
                    this.apply_item_inputs_autosave(cx);
                }
            })
            .detach();
        }
        for input in [
            &app.edit_event_name,
            &app.edit_event_date,
            &app.edit_event_venue,
            &app.edit_event_url,
            &app.edit_event_memo,
        ] {
            cx.subscribe(input, |this, _, ev: &TextInputEvent, cx| {
                if matches!(ev, TextInputEvent::Changed(_)) && !this.syncing_inputs {
                    this.apply_event_meta_inputs_autosave(cx);
                }
            })
            .detach();
        }
        for input in [
            &app.sidebar_edit_name,
            &app.sidebar_edit_date,
            &app.sidebar_edit_venue,
        ] {
            cx.subscribe(input, |this, _, ev: &TextInputEvent, cx| {
                if matches!(ev, TextInputEvent::Submitted(_)) {
                    this.commit_sidebar_inline_edit(cx);
                }
            })
            .detach();
        }
        app.sync_event_meta_inputs(cx);
        app.sync_circle_inputs(cx);
        app.check_other_instances(cx);
        app
    }

    /// 起動後に、同じ実行ファイル名で動いている別のプロセス（旧版を含む）を探して警告する。
    /// 一覧の取得は描画を止めないよう、バックグラウンドで 1 回だけ行う。
    fn check_other_instances(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async { eap_store::instance_lock::other_running_instances() })
                .await;
            if found.is_empty() {
                return;
            }
            let _ = this.update(cx, |app, cx| {
                let ids: Vec<String> = found.iter().map(u32::to_string).collect();
                app.state.set_error(format!(
                    "別の Event AutoPin（PID {}）が動いています。同じデータを同時に編集すると保存が競合します。旧版を終了してください",
                    ids.join(", ")
                ));
                app.state.extras.foreign_instances = found;
                cx.notify();
            });
        })
        .detach();
    }

    /// ジャンル欄の内容を、選択中のサークルのサークルマスターへ保存する。
    pub fn save_genre_from_input(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.state.selected_circle_index else {
            return;
        };
        let genre = self.circle_genre_input.read(cx).text().to_string();
        match self.state.set_circle_genre(index, &genre) {
            Ok(true) => self
                .state
                .set_info("ジャンルをサークルマスターへ保存しました"),
            Ok(false) => self.state.set_info("ジャンルに変更はありません"),
            Err(e) => self
                .state
                .set_error(format!("ジャンルを保存できません: {e}")),
        }
        cx.notify();
    }

    /// お気に入りを切り替えてサークルマスターへ保存する。
    pub fn toggle_favorite(&mut self, circle_idx: usize, cx: &mut Context<Self>) {
        match self.state.toggle_circle_favorite(circle_idx) {
            Ok(true) => self
                .state
                .set_info("お気に入りにしました（サークルマスターへ保存）"),
            Ok(false) => self
                .state
                .set_info("お気に入りを外しました（サークルマスターへ保存）"),
            Err(e) => self
                .state
                .set_error(format!("お気に入りを保存できません: {e}")),
        }
        cx.notify();
    }

    /// 頒布物の感想ノートを作り（追記し）、既定のアプリで開く。
    pub fn open_item_review(&mut self, circle_idx: usize, item_idx: usize, cx: &mut Context<Self>) {
        match self.state.create_item_review(circle_idx, item_idx) {
            Ok(path) => match crate::features::open_in_default_app(&path) {
                Ok(()) => self
                    .state
                    .set_info(format!("感想ノートを開きました: {}", path.display())),
                Err(e) => self
                    .state
                    .set_error(format!("感想ノートは作りましたが開けません: {e}")),
            },
            Err(e) => self.state.set_error(format!("感想ノートを作れません: {e}")),
        }
        cx.notify();
    }

    /// 画像ビューアで前（-1）・次（+1）の画像へ。サークルの画像なら、端で前後のサークルへ移る。
    pub fn viewer_step(&mut self, direction: i32, cx: &mut Context<Self>) {
        views::image_viewer::navigate(self, direction, cx);
    }
    fn on_viewer_prev(&mut self, _: &ViewerPrev, _window: &mut Window, cx: &mut Context<Self>) {
        if self.state.viewer.is_some() {
            self.viewer_step(-1, cx);
        } else if self.state.active_tab == ActiveTab::Map {
            if self.state.switch_map_by_offset(-1) {
                cx.notify();
            }
        } else {
            cx.propagate();
        }
    }

    fn on_viewer_next(&mut self, _: &ViewerNext, _window: &mut Window, cx: &mut Context<Self>) {
        if self.state.viewer.is_some() {
            self.viewer_step(1, cx);
        } else if self.state.active_tab == ActiveTab::Map {
            if self.state.switch_map_by_offset(1) {
                cx.notify();
            }
        } else {
            cx.propagate();
        }
    }

    /// 倍率を変え、表示領域の中心が指していた内容の位置を保つようにスクロールする。
    pub fn zoom_viewer(&mut self, change: ZoomChange, cx: &mut Context<Self>) {
        let Some(viewer) = self.state.viewer.as_mut() else {
            return;
        };
        let before = viewer.zoom;
        match change {
            ZoomChange::In => viewer.zoom_in(),
            ZoomChange::Out => viewer.zoom_out(),
            ZoomChange::Reset => viewer.reset_zoom(),
        }
        let after = viewer.zoom;
        if before > 0.0 && (after - before).abs() > f32::EPSILON {
            let offset = self.viewer_scroll.offset();
            let size = self.viewer_scroll.bounds().size;
            let (x, y) = anchored_offset(
                (f32::from(offset.x), f32::from(offset.y)),
                (f32::from(size.width), f32::from(size.height)),
                after / before,
            );
            let handle = self.viewer_scroll.clone();
            // 内容の大きさが変わる次の描画のあとに位置を合わせる（先に動かすと範囲内へ丸められる）。
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                let _ = this.update(cx, |_app, cx| {
                    handle.set_offset(point(px(x), px(y)));
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// モデル一覧の取得を 1 回だけ始める（実行中の連打は無視する）。
    pub fn run_catalog_fetch(&mut self, cx: &mut Context<Self>) {
        if self.state.start_catalog_fetch() {
            self.schedule_task_poll(cx);
        }
        cx.notify();
    }

    pub fn run_update_check(&mut self, cx: &mut Context<Self>) {
        if self.state.start_update_check() {
            self.schedule_task_poll(cx);
        }
        cx.notify();
    }

    pub fn run_update_download(&mut self, cx: &mut Context<Self>) {
        match self.state.start_update_download() {
            Ok(true) => self.schedule_task_poll(cx),
            Ok(false) => {}
            Err(e) => self.state.set_error(format!("{e}")),
        }
        cx.notify();
    }

    /// 取得済みの更新を適用して終了する（差し替えは終了後にスクリプトが行い、再起動する）。
    pub fn apply_update_and_quit(&mut self, cx: &mut Context<Self>) {
        if self.state.dirty {
            self.state
                .set_error("未保存の変更があります。先に保存してから更新してください");
            cx.notify();
            return;
        }
        match self.state.apply_update() {
            Ok(()) => cx.quit(),
            Err(e) => {
                self.state.set_error(format!("更新を適用できません: {e}"));
                cx.notify();
            }
        }
    }

    /// モデル一覧・更新の取得の完了を待って画面へ反映する。
    pub fn schedule_task_poll(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let running = this
                    .update(cx, |app, cx| {
                        let catalog = app.state.poll_catalog();
                        let update = app.state.poll_update();
                        if catalog || update {
                            cx.notify();
                        }
                        app.state.extras.tasks_running()
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        })
        .detach();
    }

    /// 解析ジョブを予約し、ほかに待つジョブが無ければすぐ実行する。結果はキューのログに出る。
    pub fn after_enqueue(&mut self, label: &str, job: anyhow::Result<i64>, cx: &mut Context<Self>) {
        match job {
            Ok(id) => match self.state.start_worker_if_only_pending(id) {
                Ok(true) => {
                    self.schedule_worker_poll(cx);
                    self.state.set_info(format!(
                        "{label}（ジョブ #{id}）を実行しています。結果は「収集・解析キュー」のログに出ます"
                    ));
                }
                Ok(false) => self.state.set_info(format!(
                    "{label}（ジョブ #{id}）を予約しました。「収集・解析キュー」の「キュー処理を開始」で実行します"
                )),
                Err(e) => self.state.set_error(format!("{e}")),
            },
            Err(e) => self.state.set_error(format!("{label}を予約できません: {e}")),
        }
        cx.notify();
    }

    pub fn sync_event_meta_inputs(&mut self, cx: &mut Context<Self>) {
        self.syncing_inputs = true;
        if let Some(loaded) = &self.state.current_event {
            let ev = loaded.document.event();
            let name = ev.text("name").to_string();
            let date = ev.text("date").to_string();
            let venue = ev.text("venue").to_string();
            let url = ev.text("event_url").to_string();
            let memo = ev.text("memo").to_string();
            self.state.event_memo_expanded = !memo.is_empty();
            self.edit_event_name
                .update(cx, |i, cx| i.set_text(name, cx));
            self.edit_event_date
                .update(cx, |i, cx| i.set_text(date, cx));
            self.edit_event_venue
                .update(cx, |i, cx| i.set_text(venue, cx));
            self.edit_event_url.update(cx, |i, cx| i.set_text(url, cx));
            self.edit_event_memo
                .update(cx, |i, cx| i.set_text(memo, cx));
        }
        self.syncing_inputs = false;
        self.sync_crawl_inputs(cx);
    }

    /// 巡回・解析フォームへ、選択イベントの出力先・開催日・URL を入れる。
    /// 同じイベントのままなら、利用者が編集した入力を上書きしない。
    pub fn sync_crawl_inputs(&mut self, cx: &mut Context<Self>) {
        let current = self
            .state
            .current_event
            .as_ref()
            .map(|loaded| loaded.entry.dir_name.clone());
        if self.crawl_bound_dir == current {
            return;
        }
        self.crawl_bound_dir = current;
        self.crawl_ui = Default::default();
        let defaults = self.state.crawl_defaults();
        self.crawl_url_input
            .update(cx, |i, cx| i.set_text(defaults.urls, cx));
        self.crawl_output_input
            .update(cx, |i, cx| i.set_text(defaults.output_dir, cx));
        self.crawl_date_input
            .update(cx, |i, cx| i.set_text(defaults.event_date, cx));
        self.crawl_days_before_input
            .update(cx, |i, cx| i.set_text(defaults.days_before, cx));
        self.crawl_days_after_input
            .update(cx, |i, cx| i.set_text(defaults.days_after, cx));
    }

    /// 巡回・解析フォームを、選択イベントの保存値（出力先・開催日・URL・収集オプション）へ戻す。
    pub fn reset_crawl_form(&mut self, cx: &mut Context<Self>) {
        self.crawl_bound_dir = None;
        self.state.reset_crawl_options();
        self.sync_crawl_inputs(cx);
    }

    /// 現在の入力欄と収集オプションから、巡回・解析フォームを作る。
    pub fn crawl_form(&self, cx: &App) -> eap_pipeline::crawl::CrawlForm {
        let mut form = self.state.crawl_form(
            self.crawl_url_input.read(cx).text(),
            self.crawl_output_input.read(cx).text(),
            self.crawl_date_input.read(cx).text(),
            self.crawl_days_before_input.read(cx).text(),
            self.crawl_days_after_input.read(cx).text(),
        );
        self.crawl_ui.apply(&mut form, cx);
        form
    }

    pub fn sync_circle_inputs(&mut self, cx: &mut Context<Self>) {
        self.circle_extra.sync(&self.state, cx);
        self.syncing_inputs = true;
        if let Some(circle) = self.state.selected_circle() {
            let name = circle.name().to_string();
            let penname = circle.penname().to_string();
            let space = circle.space().to_string();
            let hall = circle.hall().to_string();
            let twitter = circle.text("twitter_url").to_string();
            let website = circle.text("website_url").to_string();
            let memo = circle.text("memo").to_string();
            let first_x_url = memo
                .lines()
                .map(str::trim)
                .find(|l| l.contains("x.com/") || l.contains("twitter.com/"))
                .unwrap_or("")
                .to_string();
            self.state.ensure_circle_master();
            let genre = self.state.circle_master_flags(&name, &penname).1;
            self.circle_name_input
                .update(cx, |i, cx| i.set_text(name, cx));
            self.circle_penname_input
                .update(cx, |i, cx| i.set_text(penname, cx));
            self.circle_space_input
                .update(cx, |i, cx| i.set_text(space, cx));
            self.circle_hall_input
                .update(cx, |i, cx| i.set_text(hall, cx));
            self.circle_twitter_input
                .update(cx, |i, cx| i.set_text(twitter, cx));
            self.circle_website_input
                .update(cx, |i, cx| i.set_text(website, cx));
            self.circle_memo_input
                .update(cx, |i, cx| i.set_text(memo, cx));
            self.circle_genre_input
                .update(cx, |i, cx| i.set_text(genre, cx));
            self.reprocess_url_input
                .update(cx, |i, cx| i.set_text(first_x_url, cx));
        }
        self.syncing_inputs = false;
    }

    pub fn sync_settings_inputs(&mut self, cx: &mut Context<Self>) {
        self.settings_form = views::settings::SettingsForm::new(&self.state.desktop_config, cx);
        let py = self.state.desktop_config.python_exe.clone();
        let timeout = self.state.desktop_config.timeout_ms.to_string();
        let ocr_mode = self.state.desktop_config.unlimited_ocr_mode.clone();
        let ocr_model = self.state.desktop_config.unlimited_ocr_model.clone();
        let keys = self.state.env_keys.clone();
        let foam = self.state.desktop_config.foam_dir.clone();
        self.cfg_foam_input.update(cx, |i, cx| i.set_text(foam, cx));
        self.cfg_python_input.update(cx, |i, cx| i.set_text(py, cx));
        self.cfg_timeout_input
            .update(cx, |i, cx| i.set_text(timeout, cx));
        self.cfg_ocr_mode_input
            .update(cx, |i, cx| i.set_text(ocr_mode, cx));
        self.cfg_ocr_model_input
            .update(cx, |i, cx| i.set_text(ocr_model, cx));
        self.env_openai_input
            .update(cx, |i, cx| i.set_text(keys.openai_api_key, cx));
        self.env_gemini_input
            .update(cx, |i, cx| i.set_text(keys.gemini_api_key, cx));
        self.env_anthropic_input
            .update(cx, |i, cx| i.set_text(keys.anthropic_api_key, cx));
        self.env_xai_input
            .update(cx, |i, cx| i.set_text(keys.xai_api_key, cx));
        for (index, (primary, fallback)) in self.role_model_inputs.iter().enumerate() {
            let Some(draft) = self.state.settings.roles.get(index) else {
                continue;
            };
            let (p, f) = (draft.primary.model.clone(), draft.fallback.model.clone());
            primary.update(cx, |i, cx| i.set_text(p, cx));
            fallback.update(cx, |i, cx| i.set_text(f, cx));
        }
        let monitor = self.state.settings.event_monitor_saved.clone();
        self.event_monitor_input
            .update(cx, |i, cx| i.set_text(monitor, cx));
    }

    /// 1 つの role の下書きのモデルを、入力欄へ戻す（保存した role だけを読み直した後に使う）。
    pub fn sync_role_inputs(&mut self, role_index: usize, cx: &mut Context<Self>) {
        let (Some((primary, fallback)), Some(draft)) = (
            self.role_model_inputs.get(role_index),
            self.state.settings.roles.get(role_index),
        ) else {
            return;
        };
        let (p, f) = (draft.primary.model.clone(), draft.fallback.model.clone());
        primary.update(cx, |i, cx| i.set_text(p, cx));
        fallback.update(cx, |i, cx| i.set_text(f, cx));
    }

    /// 選択中の頒布物の値を編集欄へ入れる。
    pub fn sync_item_inputs(&mut self, cx: &mut Context<Self>) {
        self.syncing_inputs = true;
        let values = self.state.selected_circle().and_then(|circle| {
            let index = self.state.selected_item_index?;
            let item = circle.array("items")?.get(index)?;
            let text = |key: &str| {
                item.get(key)
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            let name = match item {
                serde_json::Value::String(name) => name.clone(),
                _ => text("name"),
            };
            let price = item
                .get("price")
                .and_then(serde_json::Value::as_i64)
                .map(|price| price.to_string())
                .unwrap_or_default();
            Some((name, price, text("type"), text("description")))
        });
        let (name, price, item_type, description) = values.unwrap_or_default();
        self.item_edit_name.update(cx, |i, cx| i.set_text(name, cx));
        self.item_edit_price
            .update(cx, |i, cx| i.set_text(price, cx));
        self.item_edit_type
            .update(cx, |i, cx| i.set_text(item_type, cx));
        self.item_edit_description
            .update(cx, |i, cx| i.set_text(description, cx));
        self.syncing_inputs = false;
    }

    /// 設定画面で provider を選ぶ。モデル欄が空なら、そのプロバイダーの候補の先頭を入れる。
    pub fn choose_role_provider(
        &mut self,
        role_index: usize,
        which: eap_core::llm_settings::Which,
        provider: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.state.settings.roles.get_mut(role_index) {
            draft.choose_provider(which, provider);
        }
        let Some((primary, fallback)) = self.role_model_inputs.get(role_index).cloned() else {
            return;
        };
        let input = match which {
            eap_core::llm_settings::Which::Primary => primary,
            eap_core::llm_settings::Which::Fallback => fallback,
        };
        if input.read(cx).text().trim().is_empty()
            && let Some(first) = eap_core::llm_settings::model_suggestions(provider).first()
        {
            input.update(cx, |i, cx| i.set_text(*first, cx));
            if let Some(draft) = self.state.settings.roles.get_mut(role_index) {
                draft.set_model(which, first);
            }
        }
        cx.notify();
    }

    /// モデルの候補を選ぶ（入力欄にも入る）。
    pub fn choose_role_model(
        &mut self,
        role_index: usize,
        which: eap_core::llm_settings::Which,
        model: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some((primary, fallback)) = self.role_model_inputs.get(role_index).cloned() {
            let input = match which {
                eap_core::llm_settings::Which::Primary => primary,
                eap_core::llm_settings::Which::Fallback => fallback,
            };
            input.update(cx, |i, cx| i.set_text(model, cx));
        }
        if let Some(draft) = self.state.settings.roles.get_mut(role_index) {
            draft.set_model(which, model);
        }
        cx.notify();
    }

    /// 推論強度を選ぶ。入力欄のモデルを先に反映し、そのモデルが対応する値へ寄せる。
    pub fn choose_role_effort(
        &mut self,
        role_index: usize,
        which: eap_core::llm_settings::Which,
        effort: &str,
        cx: &mut Context<Self>,
    ) {
        let model = self
            .role_model_inputs
            .get(role_index)
            .map(|(primary, fallback)| match which {
                eap_core::llm_settings::Which::Primary => primary.read(cx).text().to_string(),
                eap_core::llm_settings::Which::Fallback => fallback.read(cx).text().to_string(),
            })
            .unwrap_or_default();
        if let Some(draft) = self.state.settings.roles.get_mut(role_index) {
            draft.set_model(which, &model);
            draft.choose_effort(which, effort);
        }
        cx.notify();
    }

    /// 入力欄のモデルと選択を、1 つの role として `config.yaml` へ保存する。
    pub fn save_role_from_inputs(&mut self, role_index: usize, cx: &mut Context<Self>) {
        let Some((primary, fallback)) = self.role_model_inputs.get(role_index).cloned() else {
            return;
        };
        let (primary, fallback) = (
            primary.read(cx).text().to_string(),
            fallback.read(cx).text().to_string(),
        );
        match self.state.save_llm_role(role_index, &primary, &fallback) {
            Ok(reloaded) => {
                for index in reloaded {
                    self.sync_role_inputs(index, cx);
                }
                let name = self.state.role_name(role_index);
                self.state.set_info(format!(
                    "{name}の設定を保存しました（config.yaml の他の項目は保持）"
                ));
            }
            Err(e) => self.state.set_error(format!("{e}")),
        }
        cx.notify();
    }

    /// Grok の疎通確認を 1 回だけ始める（実行中の連打は無視する）。
    pub fn run_grok_probe(&mut self, cx: &mut Context<Self>) {
        if self.state.start_grok_probe() {
            self.schedule_probe_poll(cx);
        }
        cx.notify();
    }

    /// 入力欄の EventMonitor の場所を `.env` へ保存する。
    pub fn save_event_monitor_from_input(&mut self, cx: &mut Context<Self>) {
        let value = self.event_monitor_input.read(cx).text().to_string();
        match self.state.save_event_monitor_path(&value) {
            Ok(true) => self
                .state
                .set_info(".env の EventMonitor の場所を更新しました"),
            Ok(false) => self.state.set_info("EventMonitor の場所に変更はありません"),
            Err(e) => self.state.set_error(format!("{e}")),
        }
        cx.notify();
    }

    /// 編集欄の値を、選択中の頒布物へ反映する。
    pub fn apply_item_edit(&mut self, cx: &mut Context<Self>) {
        let (Some(circle), Some(item)) = (
            self.state.selected_circle_index,
            self.state.selected_item_index,
        ) else {
            return;
        };
        let (name, price, item_type, description) = (
            self.item_edit_name.read(cx).text().to_string(),
            self.item_edit_price.read(cx).text().to_string(),
            self.item_edit_type.read(cx).text().to_string(),
            self.item_edit_description.read(cx).text().to_string(),
        );
        match self
            .state
            .update_item(circle, item, &name, &price, &item_type, &description)
        {
            Ok(()) => self.state.set_info("頒布物を反映しました（Ctrl+S で保存）"),
            Err(e) => self.state.set_error(format!("{e}")),
        }
        cx.notify();
    }

    /// Grok の疎通確認の完了を待って画面へ反映する（確認は明示操作 1 回につき 1 回だけ）。
    pub fn schedule_probe_poll(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let finished = this
                    .update(cx, |app, cx| {
                        let done = app.state.poll_grok_probe();
                        if done {
                            cx.notify();
                        }
                        done || !app.state.grok_probe.is_running()
                    })
                    .unwrap_or(true);
                if finished {
                    break;
                }
            }
        })
        .detach();
    }

    /// キャッシュ済み画像を返す。未デコードならバックグラウンドスレッドで Rust デコードを開始する。
    pub fn request_image(
        &self,
        path: &std::path::Path,
        max_edge: u32,
        cx: &mut Context<Self>,
    ) -> Option<DecodedImage> {
        let (cached, should_load) = self.images.get_or_mark_loading(path, max_edge);
        if let Some(entry) = cached {
            return match entry {
                ImageEntry::Ready(img) => Some(img),
                ImageEntry::Failed(_) => None,
            };
        }
        if should_load {
            let store = self.images.clone();
            let owned_path = path.to_path_buf();
            let key_path = owned_path.clone();
            cx.spawn(async move |this, cx| {
                let decoded = cx
                    .background_executor()
                    .spawn(async move { decode_to_render_image(&owned_path, max_edge) })
                    .await;
                let entry = match decoded {
                    Ok(img) => ImageEntry::Ready(img),
                    Err(err) => ImageEntry::Failed(err),
                };
                store.insert(key_path, max_edge, entry);
                let _ = this.update(cx, |_this, cx| cx.notify());
            })
            .detach();
        }
        None
    }

    /// バックグラウンドワーカー完了通知をポーリングする。
    pub fn schedule_worker_poll(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                let keep_going = this
                    .update(cx, |app, cx| {
                        app.state.refresh_queue();
                        let running = app
                            .state
                            .worker_running
                            .load(std::sync::atomic::Ordering::SeqCst);
                        let finished_msg = if !running {
                            app.state
                                .worker_message
                                .lock()
                                .ok()
                                .and_then(|mut guard| guard.take())
                        } else {
                            None
                        };
                        if let Some(msg) = finished_msg {
                            app.state.set_info(msg.clone());
                            app.state.reload_events();
                            app.state.reload_preview();
                            // 自動ピン配置・再処理が書いた event.json を、未保存の編集が無ければ読み直す。
                            match app.state.refresh_current_event() {
                                crate::features::EventRefresh::Reloaded => {
                                    app.sync_circle_inputs(cx);
                                    app.state.set_info(format!(
                                        "{msg}（ジョブが更新したイベントを読み直しました）"
                                    ));
                                }
                                crate::features::EventRefresh::KeptUnsaved => {
                                    app.state.set_error(format!(
                                        "{msg}（ジョブがイベントを更新しました。F5 で未保存の変更を破棄するか確認できます）"
                                    ));
                                }
                                crate::features::EventRefresh::Unchanged => {}
                            }
                        }
                        cx.notify();
                        running
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// 変更をデバウンス（400ms）して自動保存する。
    pub fn schedule_autosave(&mut self, cx: &mut Context<Self>) {
        if !self.state.dirty {
            return;
        }
        self.autosave_generation = self.autosave_generation.wrapping_add(1);
        let generation = self.autosave_generation;
        self.autosave_pending = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.autosave_generation == generation && app.state.dirty {
                    let _ = app.flush_autosave(cx);
                }
            });
        })
        .detach();
    }

    /// 保留中の自動保存を即座にディスクへ反映する。成功すれば `true`。
    pub fn flush_autosave(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.state.dirty {
            self.autosave_pending = false;
            return true;
        }
        match self.state.save_current_event() {
            Ok(_) => {
                self.autosave_pending = false;
                self.confirm_discard_reload = false;
                cx.notify();
                true
            }
            Err(e) => {
                self.autosave_pending = false;
                self.state.set_error(format!("自動保存エラー: {e}"));
                cx.notify();
                false
            }
        }
    }

    fn apply_circle_inputs_autosave(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.state.selected_circle_index else {
            return;
        };
        let name = self.circle_name_input.read(cx).text().to_string();
        if name.trim().is_empty() {
            return;
        }
        let penname = self.circle_penname_input.read(cx).text().to_string();
        let space = self.circle_space_input.read(cx).text().to_string();
        let hall = self.circle_hall_input.read(cx).text().to_string();
        let twitter = self
            .state
            .selected_circle()
            .map(|c| c.text("twitter_url").to_owned())
            .unwrap_or_default();
        let website = self
            .state
            .selected_circle()
            .map(|c| c.text("website_url").to_owned())
            .unwrap_or_default();
        let memo = self.circle_memo_input.read(cx).text().to_string();
        if self
            .state
            .update_circle_fields(
                index, &name, &penname, &space, &hall, &twitter, &website, &memo,
            )
            .is_ok()
        {
            self.schedule_autosave(cx);
            cx.notify();
        }
    }

    fn apply_item_inputs_autosave(&mut self, cx: &mut Context<Self>) {
        let (Some(circle), Some(item)) = (
            self.state.selected_circle_index,
            self.state.selected_item_index,
        ) else {
            return;
        };
        let name = self.item_edit_name.read(cx).text().to_string();
        if name.trim().is_empty() {
            return;
        }
        let price = self.item_edit_price.read(cx).text().to_string();
        let item_type = self.item_edit_type.read(cx).text().to_string();
        let description = self.item_edit_description.read(cx).text().to_string();
        if self
            .state
            .update_item(circle, item, &name, &price, &item_type, &description)
            .is_ok()
        {
            self.schedule_autosave(cx);
            cx.notify();
        }
    }

    fn apply_event_meta_inputs_autosave(&mut self, cx: &mut Context<Self>) {
        let Some(completed) = self.state.current_event.as_ref().map(|ev| {
            ev.document
                .event()
                .get("completed")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        }) else {
            return;
        };
        let name = self.edit_event_name.read(cx).text().to_string();
        if name.trim().is_empty() {
            return;
        }
        let date = self.edit_event_date.read(cx).text().to_string();
        let venue = self.edit_event_venue.read(cx).text().to_string();
        let url = self.edit_event_url.read(cx).text().to_string();
        let memo = self.edit_event_memo.read(cx).text().to_string();
        if self
            .state
            .update_current_event_meta(&name, &date, &venue, &url, &memo, completed)
            .is_ok()
        {
            self.schedule_autosave(cx);
            cx.notify();
        }
    }

    /// タブを切り替え、保留中の自動保存をフラッシュし、適切なフォーカス先へ移す。
    pub fn switch_tab(&mut self, tab: ActiveTab, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.flush_autosave(cx);
        if self.state.active_tab == ActiveTab::CatalogNotices && tab != ActiveTab::CatalogNotices {
            self.catalog_ui.menu = None;
            self.catalog_ui.stop_session();
        }
        self.state.open_help_popover = None;
        self.state.context_menu = None;
        self.state.priority_dropdown = None;
        self.state.close_viewer();
        self.state.active_tab = tab;
        if tab == ActiveTab::Queue {
            self.state.refresh_queue();
        } else if tab == ActiveTab::Settings {
            self.state.reload_settings();
            self.sync_settings_inputs(cx);
        }
        if tab == ActiveTab::History {
            let focus = self.history_search_input.focus_handle(cx);
            window.focus(&focus, cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    pub fn select_event_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.state.selected_event_index == Some(index) && self.state.current_event.is_some() {
            return;
        }
        if self.state.dirty && !self.flush_autosave(cx) {
            return;
        }
        self.editing_sidebar_event = None;
        self.state.confirm_delete_event = false;
        self.state.context_menu = None;
        self.state.priority_dropdown = None;
        match self.state.select_event(index) {
            Ok(()) => {
                self.image_paste = Default::default();
                self.catalog_ui.reset();
                self.confirm_discard_reload = false;
                self.sync_event_meta_inputs(cx);
                self.sync_circle_inputs(cx);
                self.state.banner = None;
            }
            Err(e) => self.state.set_error(format!("イベント読込エラー: {e}")),
        }
        cx.notify();
    }

    pub fn start_sidebar_inline_edit(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ev) = self.state.events.get(index).cloned() else {
            return;
        };
        self.editing_sidebar_event = Some(index);
        self.sidebar_edit_name
            .update(cx, |i, cx| i.set_text(ev.name, cx));
        self.sidebar_edit_date
            .update(cx, |i, cx| i.set_text(ev.date, cx));
        self.sidebar_edit_venue
            .update(cx, |i, cx| i.set_text(ev.venue, cx));
        let focus = self.sidebar_edit_name.focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    pub fn commit_sidebar_inline_edit(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.editing_sidebar_event else {
            return;
        };
        let name = self.sidebar_edit_name.read(cx).text().to_string();
        let date = self.sidebar_edit_date.read(cx).text().to_string();
        let venue = self.sidebar_edit_venue.read(cx).text().to_string();
        match self.state.update_event_inline(index, &name, &date, &venue) {
            Ok(()) => {
                self.editing_sidebar_event = None;
                self.sync_event_meta_inputs(cx);
                self.state.set_info("イベント情報を更新しました");
            }
            Err(e) => self.state.set_error(format!("イベント更新エラー: {e}")),
        }
        cx.notify();
    }

    pub fn cancel_sidebar_inline_edit(&mut self, cx: &mut Context<Self>) {
        self.editing_sidebar_event = None;
        cx.notify();
    }

    pub fn open_priority_dropdown(
        &mut self,
        circle_index: usize,
        anchor: (f32, f32),
        cx: &mut Context<Self>,
    ) {
        self.state.context_menu = None;
        self.state.open_help_popover = None;
        self.state.priority_dropdown = Some(PriorityDropdownState {
            circle_index,
            x: anchor.0,
            y: anchor.1,
        });
        cx.notify();
    }

    pub fn open_context_menu(
        &mut self,
        position: (f32, f32),
        items: Vec<ContextMenuItem>,
        cx: &mut Context<Self>,
    ) {
        self.state.priority_dropdown = None;
        self.state.open_help_popover = None;
        self.state.context_menu = Some(ContextMenuState {
            x: position.0,
            y: position.1,
            title: None,
            items,
        });
        cx.notify();
    }

    pub fn toggle_help_popover(&mut self, id: &'static str, cx: &mut Context<Self>) {
        self.state.context_menu = None;
        self.state.priority_dropdown = None;
        if self.state.open_help_popover == Some(id) {
            self.state.open_help_popover = None;
        } else {
            self.state.open_help_popover = Some(id);
        }
        cx.notify();
    }

    fn execute_context_menu_action(
        &mut self,
        action: ContextMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.context_menu = None;
        match action {
            ContextMenuAction::EventEdit(idx) => {
                self.start_sidebar_inline_edit(idx, window, cx);
            }
            ContextMenuAction::EventToggleCompleted(idx) => {
                match self.state.toggle_event_completed(idx) {
                    Ok(completed) => self.state.set_info(if completed {
                        "イベントを完了にしました"
                    } else {
                        "イベントの完了を解除しました"
                    }),
                    Err(e) => self.state.set_error(format!("完了切替エラー: {e}")),
                }
                cx.notify();
            }
            ContextMenuAction::EventRequestDelete(idx) => {
                self.select_event_index(idx, cx);
                self.state.confirm_delete_event = true;
                cx.notify();
            }
            ContextMenuAction::CircleInsertAfter(idx) => {
                match self.state.insert_circle_after(idx) {
                    Ok(new_idx) => {
                        self.select_circle_index(new_idx, cx);
                        self.schedule_autosave(cx);
                    }
                    Err(e) => self.state.set_error(format!("サークル追加エラー: {e}")),
                }
            }
            ContextMenuAction::CircleRequestDelete(idx) => {
                self.select_circle_index(idx, cx);
                self.state.confirm_delete_circle = true;
                cx.notify();
            }
            ContextMenuAction::CircleMarkNeedsRecheck(idx) => {
                if self.state.mark_circle_needs_recheck(idx).is_ok() {
                    self.schedule_autosave(cx);
                    self.state.set_info("再確認対象にしました");
                }
                cx.notify();
            }
            ContextMenuAction::CircleToggleAbsent(idx) => {
                if self.state.toggle_circle_absent(idx).is_some() {
                    self.schedule_autosave(cx);
                }
                cx.notify();
            }
            ContextMenuAction::CircleToggleFavorite(idx) => {
                self.toggle_favorite(idx, cx);
            }
            ContextMenuAction::CircleImageOpen(idx, catalog) => {
                views::circles::open_image(self, idx, catalog, window, cx);
            }
            ContextMenuAction::CircleImagePick(idx, catalog) => {
                self.select_circle_index(idx, cx);
                crate::image_paste::select(self, idx, catalog, window, cx);
                crate::image_paste::pick(self, cx);
            }
            ContextMenuAction::CircleImageRemove(idx, catalog) => {
                self.select_circle_index(idx, cx);
                crate::image_paste::select(self, idx, catalog, window, cx);
                crate::image_paste::remove(self, cx);
            }
            ContextMenuAction::CircleRegisterCut(idx) => {
                self.select_circle_index(idx, cx);
                match self.state.register_selected_default_cut() {
                    Ok(true) => self.state.set_info("標準カットを登録しました"),
                    Ok(false) => self.state.set_info("登録済みです"),
                    Err(e) => self.state.set_error(e.to_string()),
                }
                cx.notify();
            }
            ContextMenuAction::CircleReprocess(idx) => {
                self.select_circle_index(idx, cx);
                let url = self.reprocess_url_input.read(cx).text().to_owned();
                let job = self.state.enqueue_reprocess_x_url(&url);
                self.after_enqueue("X URL 再処理", job, cx);
            }
            ContextMenuAction::CircleOpenPriority(idx) => {
                self.open_priority_dropdown(
                    idx,
                    (
                        window.mouse_position().x.into(),
                        window.mouse_position().y.into(),
                    ),
                    cx,
                );
            }
            ContextMenuAction::CircleExpandItems(idx) => {
                self.select_circle_index(idx, cx);
                self.state.expanded_circle_index = if self.state.expanded_circle_index == Some(idx)
                {
                    None
                } else {
                    Some(idx)
                };
                cx.notify();
            }
            ContextMenuAction::MapPlacePinFor(idx) => {
                self.select_circle_index(idx, cx);
                self.state.map_mode = MapMode::PlacePin;
                self.switch_tab(ActiveTab::Map, window, cx);
            }
            ContextMenuAction::MapClearPinFor(idx) => {
                if self.state.clear_pin_for_circle(idx).is_ok() {
                    self.schedule_autosave(cx);
                    self.state.set_info("ピンを解除しました");
                }
                cx.notify();
            }
            ContextMenuAction::MapAddCalibrationFromPin(idx) => {
                match self.state.add_calibration_from_pin(idx) {
                    Ok((space, x, y)) => {
                        self.schedule_autosave(cx);
                        self.state
                            .set_info(format!("校正点を追加しました: {space} ({x:.4}, {y:.4})"));
                    }
                    Err(e) => self.state.set_error(format!("{e}")),
                }
                cx.notify();
            }
            ContextMenuAction::MapJumpToCircle(idx) => {
                self.select_circle_index(idx, cx);
                self.state.expanded_circle_index = Some(idx);
                self.switch_tab(ActiveTab::Circles, window, cx);
            }
            ContextMenuAction::MapRemoveCalibration(idx) => {
                if self.state.remove_calibration_point(idx).is_ok() {
                    self.schedule_autosave(cx);
                    self.state.set_info("校正点を削除しました");
                }
                cx.notify();
            }
            ContextMenuAction::Custom(_) => {}
        }
    }

    pub fn select_circle_index(&mut self, index: usize, cx: &mut Context<Self>) {
        self.state.selected_circle_index = Some(index);
        self.state.selected_item_index = None;
        self.state.confirm_delete_circle = false;
        self.sync_circle_inputs(cx);
        self.sync_item_inputs(cx);
        cx.notify();
    }

    pub fn open_circle_viewer(
        &mut self,
        circle_idx: usize,
        image_idx: usize,
        cx: &mut Context<Self>,
    ) {
        // 前後のサークルへ移る並びは、いま画面に出ている（絞り込み後の）一覧。
        let order = self
            .state
            .filtered_circle_indices(&self.circle_search_input.read(cx).text().to_lowercase());
        if self
            .state
            .open_circle_viewer_in(circle_idx, order, image_idx)
        {
            self.viewer_scroll.set_offset(point(px(0.0), px(0.0)));
        } else {
            self.state
                .set_info("このサークルには表示できる画像がありません");
        }
        cx.notify();
    }

    pub fn open_single_image_viewer(
        &mut self,
        title: String,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if path.is_file() {
            self.viewer_scroll.set_offset(point(px(0.), px(0.)));
            self.state
                .open_viewer(title.clone(), vec![ViewerImage { label: title, path }], 0);
            cx.notify();
        }
    }

    fn save_event(&mut self, cx: &mut Context<Self>) {
        match self.state.save_current_event() {
            Ok(written) => {
                self.autosave_pending = false;
                self.confirm_discard_reload = false;
                self.state.set_info(if written {
                    "event.json を保存しました（バックアップ作成済み）"
                } else {
                    "変更はありません"
                });
            }
            Err(e) => self.state.set_error(format!("保存エラー: {e}")),
        }
        cx.notify();
    }

    fn on_save_action(&mut self, _: &SaveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        self.save_event(cx);
    }

    fn on_tab_1(&mut self, _: &Tab1, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_tab(ActiveTab::Queue, window, cx);
    }

    fn on_tab_2(&mut self, _: &Tab2, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_tab(ActiveTab::Circles, window, cx);
    }

    fn on_tab_3(&mut self, _: &Tab3, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_tab(ActiveTab::Map, window, cx);
    }

    fn on_tab_4(&mut self, _: &Tab4, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_tab(ActiveTab::History, window, cx);
    }

    fn on_tab_5(&mut self, _: &Tab5, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_tab(ActiveTab::Mobile, window, cx);
    }

    fn on_tab_6(&mut self, _: &Tab6, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_tab(ActiveTab::Settings, window, cx);
    }

    fn on_next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        let pos = ActiveTab::ALL
            .iter()
            .position(|&t| t == self.state.active_tab)
            .unwrap_or(0);
        let next = ActiveTab::ALL[(pos + 1) % ActiveTab::ALL.len()];
        self.switch_tab(next, window, cx);
    }

    fn on_prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        let pos = ActiveTab::ALL
            .iter()
            .position(|&t| t == self.state.active_tab)
            .unwrap_or(0);
        let prev = ActiveTab::ALL[(pos + ActiveTab::ALL.len() - 1) % ActiveTab::ALL.len()];
        self.switch_tab(prev, window, cx);
    }

    fn on_focus_next(&mut self, _: &FocusNext, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_next(cx);
    }

    fn on_focus_prev(&mut self, _: &FocusPrev, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_prev(cx);
    }

    pub(crate) fn save_models_for_run(&mut self, cx: &mut Context<Self>) -> bool {
        for index in 0..self.role_model_inputs.len() {
            let (primary, fallback) = &self.role_model_inputs[index];
            if self.state.settings.role_dirty(
                index,
                primary.read(cx).text(),
                fallback.read(cx).text(),
            ) {
                self.save_role_from_inputs(index, cx);
                if self
                    .state
                    .banner
                    .as_ref()
                    .is_some_and(|banner| banner.is_error)
                {
                    return false;
                }
            }
        }
        true
    }

    fn on_run_pipeline(&mut self, _: &RunPipeline, _window: &mut Window, cx: &mut Context<Self>) {
        if self.state.active_tab != ActiveTab::Queue {
            return;
        }
        if let Some(error) = self.crawl_ui.source_error(cx) {
            self.state.set_error(error);
            cx.notify();
            return;
        }
        let form = self.crawl_form(cx);
        let check = form.check();
        if !check.is_ok() {
            if let Some(first_err) = check.errors.first() {
                self.state
                    .set_error(format!("巡回・解析を開始できません: {first_err}"));
            }
            cx.notify();
            return;
        }
        if !self.save_models_for_run(cx) {
            return;
        }
        let job = self.state.enqueue_run_pipeline(&form);
        self.after_enqueue("巡回・解析", job, cx);
    }

    fn on_circle_prev(&mut self, _: &CirclePrev, _window: &mut Window, cx: &mut Context<Self>) {
        if self.state.active_tab != ActiveTab::Circles || self.state.viewer.is_some() {
            cx.propagate();
            return;
        }
        let order = self
            .state
            .filtered_circle_indices(&self.circle_search_input.read(cx).text().to_lowercase());
        if order.is_empty() {
            return;
        }
        let next_idx = match self
            .state
            .selected_circle_index
            .and_then(|cur| order.iter().position(|&i| i == cur))
        {
            Some(pos) if pos > 0 => order[pos - 1],
            Some(_) => order[0],
            None => order[0],
        };
        self.select_circle_index(next_idx, cx);
    }

    fn on_circle_next(&mut self, _: &CircleNext, _window: &mut Window, cx: &mut Context<Self>) {
        if self.state.active_tab != ActiveTab::Circles || self.state.viewer.is_some() {
            cx.propagate();
            return;
        }
        let order = self
            .state
            .filtered_circle_indices(&self.circle_search_input.read(cx).text().to_lowercase());
        if order.is_empty() {
            return;
        }
        let next_idx = match self
            .state
            .selected_circle_index
            .and_then(|cur| order.iter().position(|&i| i == cur))
        {
            Some(pos) if pos + 1 < order.len() => order[pos + 1],
            Some(pos) => order[pos],
            None => order[0],
        };
        self.select_circle_index(next_idx, cx);
    }

    fn on_toggle_circle_expand(
        &mut self,
        _: &ToggleCircleExpand,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.active_tab != ActiveTab::Circles || self.state.viewer.is_some() {
            cx.propagate();
            return;
        }
        if let Some(idx) = self.state.selected_circle_index {
            if self.state.expanded_circle_index == Some(idx) {
                self.state.expanded_circle_index = None;
            } else {
                self.state.expanded_circle_index = Some(idx);
            }
            cx.notify();
        }
    }

    fn on_rename_selected_event(
        &mut self,
        _: &RenameSelectedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(idx) = self.state.selected_event_index {
            if self.sidebar_collapsed {
                self.sidebar_collapsed = false;
            }
            self.start_sidebar_inline_edit(idx, window, cx);
        }
    }

    fn on_delete_selected_event(
        &mut self,
        _: &DeleteSelectedEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.viewer.is_some() || self.editing_sidebar_event.is_some() {
            cx.propagate();
            return;
        }
        if self.state.selected_event_index.is_some() {
            self.state.confirm_delete_event = true;
            cx.notify();
        }
    }

    fn pick_priority_by_slot(&mut self, slot: usize, cx: &mut Context<Self>) {
        let Some(dd) = self.state.priority_dropdown.take() else {
            return;
        };
        if let Some(opt) = PRIORITY_OPTIONS.get(slot)
            && self.state.set_circle_priority(dd.circle_index, opt.value)
        {
            self.schedule_autosave(cx);
        }
        cx.notify();
    }

    fn on_priority_pick_1(
        &mut self,
        _: &PriorityPick1,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pick_priority_by_slot(0, cx);
    }

    fn on_priority_pick_2(
        &mut self,
        _: &PriorityPick2,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pick_priority_by_slot(1, cx);
    }

    fn on_priority_pick_3(
        &mut self,
        _: &PriorityPick3,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pick_priority_by_slot(2, cx);
    }

    fn on_priority_pick_4(
        &mut self,
        _: &PriorityPick4,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pick_priority_by_slot(3, cx);
    }

    /// Escape の6段階優先順位:
    /// ①ヘルプポップオーバー → ②コンテキストメニュー → ③優先度ドロップダウン
    /// → ④画像ビューア → ⑤マップ配置モード/ピン追加モーダル → ⑥展開中パネル・インライン編集・フォーム
    fn on_close_overlay(&mut self, _: &CloseOverlay, _window: &mut Window, cx: &mut Context<Self>) {
        if self.sort_open {
            self.sort_open = false;
            cx.notify();
            return;
        }
        if self.settings_form.dismiss() {
            cx.notify();
            return;
        }
        if views::queue::dismiss(self, cx) || views::catalog_notices::dismiss(self, cx) {
            return;
        }

        if self.state.open_help_popover.take().is_some()
            || self.state.context_menu.take().is_some()
            || self.state.priority_dropdown.take().is_some()
        {
            cx.notify();
        } else if self.state.viewer.is_some() {
            self.state.close_viewer();
            cx.notify();
        } else if self.state.map_dragging_pin.take().is_some()
            || self.state.map_pin_add_modal.take().is_some()
        {
            cx.notify();
        } else if self.state.active_tab == ActiveTab::Map
            && self.state.map_mode != MapMode::SelectPin
        {
            self.state.map_mode = MapMode::SelectPin;
            cx.notify();
        } else if self.editing_sidebar_event.is_some() {
            self.cancel_sidebar_inline_edit(cx);
        } else if self.state.expanded_circle_index.take().is_some() {
            cx.notify();
        } else if self.state.confirm_delete_event
            || self.state.confirm_delete_circle
            || self.show_new_event_form
            || self.show_add_circle_form
            || self.show_event_meta_form
        {
            self.state.confirm_delete_event = false;
            self.state.confirm_delete_circle = false;
            self.show_new_event_form = false;
            self.show_add_circle_form = false;
            self.show_event_meta_form = false;
            cx.notify();
        }
    }

    fn on_reload_action(&mut self, _: &ReloadAll, _window: &mut Window, cx: &mut Context<Self>) {
        self.request_reload(cx);
    }

    fn request_reload(&mut self, cx: &mut Context<Self>) {
        if self.state.dirty {
            self.confirm_discard_reload = true;
            self.state
                .set_error("未保存の変更があります。再読み込みすると現在の変更が失われます");
            cx.notify();
        } else {
            self.reload_from_disk(cx);
        }
    }

    fn reload_from_disk(&mut self, cx: &mut Context<Self>) {
        match self.state.reload_from_disk() {
            Ok(()) => {
                self.autosave_pending = false;
                self.confirm_discard_reload = false;
                self.sync_event_meta_inputs(cx);
                self.sync_circle_inputs(cx);
                self.sync_settings_inputs(cx);
                self.state.set_info("最新データを再読み込みしました");
            }
            Err(e) => self.state.set_error(format!("再読み込みエラー: {e}")),
        }
        cx.notify();
    }

    fn light_theme(&self) -> bool {
        self.state
            .desktop_config
            .extra
            .get("theme")
            .and_then(|v| v.as_str())
            == Some("light")
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.sidebar_collapsed {
            return div()
                .w(px(36.0))
                .h_full()
                .flex_none()
                .flex()
                .flex_col()
                .items_center()
                .py_2()
                .gap_2()
                .bg(rgb(BG_SURFACE))
                .border_r_1()
                .border_color(rgb(BORDER_SUBTLE))
                .child(
                    div()
                        .id("btn-sidebar-expand")
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded_md()
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .text_color(rgb(TEXT_SECONDARY))
                        .hover(|s| s.bg(rgb(BG_HOVER)).text_color(rgb(TEXT_PRIMARY)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar_collapsed = false;
                            cx.notify();
                        }))
                        .child("☰"),
                );
        }

        let query = self.event_search_input.read(cx).text().to_lowercase();
        let filtered: Vec<(usize, &crate::state::EventListItem)> = self
            .state
            .events
            .iter()
            .enumerate()
            .filter(|(_, ev)| {
                query.is_empty()
                    || ev.name.to_lowercase().contains(&query)
                    || ev.date.to_lowercase().contains(&query)
                    || ev.venue.to_lowercase().contains(&query)
                    || ev.entry.dir_name.to_lowercase().contains(&query)
            })
            .collect();

        div()
            .w(gpui::rems(14.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(BG_SURFACE))
            .border_r_1()
            .border_color(rgb(BORDER_SUBTLE))
            .child(div().id("btn-sidebar-collapse").p_1().text_xs().text_color(rgb(TEXT_MUTED)).cursor_pointer().hover(|s|s.text_color(rgb(TEXT_PRIMARY))).on_click(cx.listener(|this,_,_,cx|{this.sidebar_collapsed=true;cx.notify();})).child("☰ イベント"))
.child(div().px_2().py_1().border_b_1().border_color(rgb(BORDER_STRONG)).flex().flex_col().gap_2()
.child(div().flex().items_center().justify_between().child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child("イベント一覧"))
.child(btn("btn-new-event-toggle", "+ 新規").px_2().py_1().text_xs().line_height(px(16.)).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.show_new_event_form = !this.show_new_event_form;
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(div().id("event-sort").relative().child({let rect=self.sort_bounds.clone();gpui::canvas(move|b,_,_|rect.set(b),|_,_,_,_|{}).absolute().inset_0()}).w_full().px_2().py_1().text_xs().bg(rgb(BG_ELEVATED)).rounded(px(4.)).border_1().border_color(rgb(BORDER_STRONG)).flex().justify_between().child(self.state.event_sort.label()).child("⌄").cursor_pointer().on_click(cx.listener(|this,_,_,cx|{this.sort_open = !this.sort_open;cx.notify();})))
)
.when(self.show_new_event_form, |el| {
                el.child(
                    div()
                        .p_2()
                        .bg(rgb(BG_ELEVATED))
                        .border_b_1()
                        .border_color(rgb(BORDER_STRONG))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child("新規イベント作成"),
                        )
                        .child(self.new_event_name.clone())
                        .child(self.new_event_date.clone())
                        .child(self.new_event_venue.clone())
                        .child(self.new_event_url.clone())
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(btn_primary("btn-create-event", "作成").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        let name = this.new_event_name.read(cx).text().to_string();
                                        let date = this.new_event_date.read(cx).text().to_string();
                                        let venue =
                                            this.new_event_venue.read(cx).text().to_string();
                                        let url = this.new_event_url.read(cx).text().to_string();
                                        match this
                                            .state
                                            .create_new_event(&name, &date, &venue, &url)
                                        {
                                            Ok(dir) => {
                                                this.show_new_event_form = false;
                                                this.new_event_name.update(cx, |i, cx| i.clear(cx));
                                                this.new_event_date.update(cx, |i, cx| i.clear(cx));
                                                this.new_event_venue
                                                    .update(cx, |i, cx| i.clear(cx));
                                                this.new_event_url.update(cx, |i, cx| i.clear(cx));
                                                this.sync_event_meta_inputs(cx);
                                                this.sync_circle_inputs(cx);
                                                this.state.set_info(format!(
                                                    "イベントを作成しました: {dir}"
                                                ));
                                            }
                                            Err(e) => {
                                                this.state.set_error(format!("作成失敗: {e}"));
                                            }
                                        }
                                        cx.notify();
                                    }),
                                ))
                                .child(btn("btn-cancel-new-event", "閉じる").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.show_new_event_form = false;
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
            })
            .child(
                div()
                    .id("event-list-scroll").track_scroll(&self.sidebar_scroll)
                    .flex_1()
                    .overflow_y_scroll()
                    .flex().flex_col()
.children(filtered.into_iter().map(|(orig_idx, ev)| {
                        let selected = self.state.selected_event_index == Some(orig_idx);
                        let is_editing = self.editing_sidebar_event == Some(orig_idx);

                        if is_editing {
                            return div()
                                .id(("ev-row-edit", orig_idx))
                                .p_2()
                                .rounded_md()
                                .bg(rgb(BG_ELEVATED))
                                .border_1()
                                .border_color(rgb(ACCENT))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(self.sidebar_edit_name.clone())
                                .child(self.sidebar_edit_date.clone())
                                .child(self.sidebar_edit_venue.clone())
                                .child(
                                    div()
                                        .flex()
                                        .gap_1()
                                        .child(
                                            btn_primary("btn-sidebar-edit-save", "保存").on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.commit_sidebar_inline_edit(cx);
                                                }),
                                            ),
                                        )
                                        .child(btn("btn-sidebar-edit-cancel", "取消").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.cancel_sidebar_inline_edit(cx);
                                            }),
                                        )),
                                );
                        }

                        let completed = ev.completed;
                        let total = ev.circles_count;
                        let bought = ev.bought_count.min(total);
                        let couldnt = ev.couldnt_buy_count.min(total.saturating_sub(bought));
                        let bought_ratio = if total > 0 {
                            bought as f32 / total as f32
                        } else {
                            0.0
                        };
                        let couldnt_ratio = if total > 0 {
                            couldnt as f32 / total as f32
                        } else {
                            0.0
                        };
                        div()
                            .id(("ev-row", orig_idx))
                            .flex_none().px(px(10.)).py_2()
.cursor_pointer()
                            .bg(if selected {
                                rgb(BG_SELECTED)
                            } else if completed {
                                rgb(BG_COMPLETED)
                            } else {
                                rgb(BG_SURFACE)
                            })
                            .border_1()
                            .border_color(if selected {
                                rgb(ACCENT)
                            } else {
                                rgb(BORDER_SUBTLE)
                            })
                            .hover(|s| s.bg(rgb(BG_HOVER)))
                            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                                if ev.click_count() >= 2 {
                                    this.start_sidebar_inline_edit(orig_idx, window, cx);
                                } else {
                                    this.select_event_index(orig_idx, cx);
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                    let pos =
                                        (f32::from(event.position.x), f32::from(event.position.y));
                                    this.open_context_menu(
                                        pos,
                                        vec![
                                            ContextMenuItem {
                                                label: "名前・日付・会場を編集 (F2)".into(),
                                                action: ContextMenuAction::EventEdit(orig_idx),
                                                danger: false,
                                            },
                                            ContextMenuItem {
                                                label: if completed {
                                                    "完了フラグを解除".into()
                                                } else {
                                                    "イベントを完了にする".into()
                                                },
                                                action: ContextMenuAction::EventToggleCompleted(
                                                    orig_idx,
                                                ),
                                                danger: false,
                                            },
                                            ContextMenuItem {
                                                label: "イベントを削除（退避）".into(),
                                                action: ContextMenuAction::EventRequestDelete(
                                                    orig_idx,
                                                ),
                                                danger: true,
                                            },
                                        ],
                                        cx,
                                    );
                                }),
                            )
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                     .child(div().id(("event-thumbnail",orig_idx)).when_some(ev.thumbnail.clone(),|d,path|d.on_click(cx.listener(move |this,_,_,cx|{cx.stop_propagation();this.open_single_image_viewer("イベント画像".into(),path.clone(),cx);}))).size(gpui::rems(2.25)).flex_none().mr_2().rounded(px(4.)).overflow_hidden().bg(rgb(BG_HOVER)).flex().items_center().justify_center().text_xs().child(if let Some(path)=&ev.thumbnail{gpui::img(path.clone()).size_full().object_fit(gpui::ObjectFit::Cover).into_any_element()}else{div().child(ev.name.chars().take(1).collect::<String>()).into_any_element()}))
.child(div().flex_1().min_w_0().overflow_hidden().when(completed,|s|s.opacity(0.4)).child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).truncate().child(ev.name.clone())).child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(ev.date.clone())).child(div().text_xs().text_color(rgb(TEXT_MUTED)).truncate().child(ev.venue.clone())))
.child(
                                        div()
                                            .id(("ev-done-toggle", orig_idx))
                                            .w(px(20.0))
                                            .h(px(20.0))
                                            .flex_none()
                                            .rounded_sm()
                                            .border_1()
                                            .border_color(if completed {
                                                rgb(SUCCESS)
                                            } else {
                                                rgb(BORDER_STRONG)
                                            })
                                            .bg(if completed {
                                                rgb(0x2e7d32)
                                            } else {
                                                rgb(BG_ELEVATED)
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_xs()
                                            .text_color(if completed {
                                                rgb(0xffffff)
                                            } else {
                                                rgb(TEXT_MUTED)
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                if let Err(e) =
                                                    this.state.toggle_event_completed(orig_idx)
                                                {
                                                    this.state
                                                        .set_error(format!("完了切替エラー: {e}"));
                                                }
                                                cx.notify();
                                            }))
 .child(if completed { "✓" } else { "" }))) .when(total > 0, |d| {
                                d.child(
                                    div()
                                        .w_full()
                                        .h(px(4.0))
                                        .rounded_full()
                                        .overflow_hidden()
                                        .bg(rgb(PROGRESS_TRACK))
                                        .flex()
                                        .flex_row()
                                        .when(bought > 0, |bar| {
                                            bar.child(
                                                div()
                                                    .h_full()
                                                    .w(relative(bought_ratio))
                                                    .bg(rgb(SUCCESS)),
                                            )
                                        })
                                        .when(couldnt > 0, |bar| {
                                            bar.child(
                                                div()
                                                    .h_full()
                                                    .w(relative(couldnt_ratio))
                                                    .bg(rgb(DANGER)),
                                            )
                                        }),
                                )
                            })
                    })),
            )
            .when(
                self.state.confirm_delete_event && self.state.current_event.is_some(),
                |el| {
                    el.child(
                        div()
                            .p_2()
                            .bg(rgb(DANGER).opacity(0.14))
                            .border_t_1()
                            .border_color(rgb(DANGER))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .child("選択中イベントを退避削除しますか？"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(btn_danger("btn-sidebar-del-confirm", "退避削除").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            match this.state.delete_current_event() {
                                                Ok(dir) => {
                                                    this.show_event_meta_form = false;
                                                    this.sync_event_meta_inputs(cx);
                                                    this.sync_circle_inputs(cx);
                                                    this.state.set_info(format!(
                                                        "イベント {dir} をバックアップ領域へ退避しました"
                                                    ));
                                                }
                                                Err(e) => {
                                                    this.state.set_error(format!("削除失敗: {e}"));
                                                }
                                            }
                                            cx.notify();
                                        }),
                                    ))
                                    .child(btn("btn-sidebar-del-cancel", "取消").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.state.confirm_delete_event = false;
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                },
            )
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let circle_count = self
            .state
            .current_event
            .as_ref()
            .map(|ev| ev.document.circles().len());

        let (save_label, save_color) = if self.autosave_pending {
            ("保存中...", WARNING)
        } else if self.state.dirty {
            ("未保存", WARNING)
        } else {
            ("", TEXT_MUTED)
        };

        div()
            .w_full()
            .bg(rgb(BG_SURFACE))
            .border_b_1()
            .border_color(rgb(BORDER_SUBTLE))
            .flex()
            .flex_col()
            .child(
                // 1段のフラットなタブバー + 右側のコンパクトなイベント名・保存状態・再読込
                div()
                    .w_full()

                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()

                            .children(ActiveTab::ALL.into_iter().map(|tab| {
                                let active = self.state.active_tab == tab;
                                let label = if tab == ActiveTab::Circles {
                                    match circle_count {
                                        Some(n) => format!("{} ({n})", tab.label()),
                                        None => tab.label().to_string(),
                                    }
                                } else {
                                    tab.label().to_string()
                                };
                                div()
                                    .id(("tab", tab as usize))
                                    .px_4()
                                    .py_2()
                                    .cursor_pointer()
                                    .text_sm()
                                    .font_weight(if active {
                                        gpui::FontWeight::SEMIBOLD
                                    } else {
                                        gpui::FontWeight::NORMAL
                                    })
                                    .border_b_2()
                                    .border_color(if active {
                                        rgb(ACCENT)
                                    } else {
                                        rgb(BG_SURFACE)
                                    })
                                    .text_color(if active {
                                        rgb(ACCENT)
                                    } else {
                                        rgb(TEXT_MUTED)
                                    })
                                    .hover(|s| {
                                        if active {
                                            s
                                        } else {
                                            s.bg(rgb(BG_HOVER)).text_color(rgb(TEXT_PRIMARY))
                                        }
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.switch_tab(tab, window, cx);
                                    }))
                                    .child(label)
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().id("theme-toggle").cursor_pointer().p_1().text_base()
                                .text_color(rgb(TEXT_MUTED)).hover(|s|s.text_color(rgb(TEXT_PRIMARY)))
                                .child(if self.light_theme() {"☾"} else {"☼"})
                                .on_click(cx.listener(|this,_,_,cx|{
                                    let mut config = this.state.desktop_config.clone();
                                    config.extra.insert("theme".into(), serde_json::json!(if this.light_theme() {"dark"} else {"light"}));
                                    match eap_store::config_store::save_desktop_config(&this.state.desktop_config_path, &config) {
                                        Ok(()) => this.state.desktop_config = config,
                                        Err(e) => this.state.set_error(format!("配色を保存できませんでした {e}")),
                                    }
                                    cx.notify();
                                })))
                            .when(!self.state.extras.foreign_instances.is_empty(), |d| {
                                d.child(badge("別インスタンス起動中", rgb(DANGER)))
                            })
                            .when(!save_label.is_empty(), |d| {
                                d.child(
                                    div()
                                        .id("btn-save")
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(rgb(save_color))
                                        .hover(|s| s.bg(rgb(BG_HOVER)))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_event(cx);
                                        }))
                                        .child(save_label),
                                )
                            })
                            .child(if self.confirm_discard_reload && self.state.dirty {
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(btn_danger("btn-reload-discard", "破棄して再読込").on_click(
                                        cx.listener(|this, _, _, cx| this.reload_from_disk(cx)),
                                    ))
                                    .child(btn("btn-reload-cancel", "取消").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.confirm_discard_reload = false;
                                            this.state.banner = None;
                                            cx.notify();
                                        }),
                                    ))
                            } else { div() }),
                    ),
            )
            .when(self.show_event_meta_form && self.state.current_event.is_some(), |el| {
                let completed = self
                    .state
                    .current_event
                    .as_ref()
                    .and_then(|ev| {
                        ev.document
                            .event()
                            .get("completed")
                            .and_then(serde_json::Value::as_bool)
                    })
                    .unwrap_or(false);
                el.child(
                    div()
                        .mx_3()
                        .mb_2()
                        .p_3()
                        .rounded_md()
                        .bg(rgb(BG_ELEVATED))
                        .border_1()
                        .border_color(rgb(BORDER_STRONG))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(div().flex_1().child(self.edit_event_name.clone()))
                                .child(div().w(px(140.0)).child(self.edit_event_date.clone()))
                                .child(div().flex_1().child(self.edit_event_venue.clone())),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(div().flex_1().child(self.edit_event_url.clone()))
                                .child(div().flex_1().child(self.edit_event_memo.clone())),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            btn(
                                                "btn-toggle-ev-completed",
                                                if completed {
                                                    "完了フラグ: 済（解除）"
                                                } else {
                                                    "完了フラグ: 未（完了にする）"
                                                },
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let name =
                                                    this.edit_event_name.read(cx).text().to_string();
                                                let date =
                                                    this.edit_event_date.read(cx).text().to_string();
                                                let venue = this
                                                    .edit_event_venue
                                                    .read(cx)
                                                    .text()
                                                    .to_string();
                                                let url =
                                                    this.edit_event_url.read(cx).text().to_string();
                                                let memo =
                                                    this.edit_event_memo.read(cx).text().to_string();
                                                if this
                                                    .state
                                                    .update_current_event_meta(
                                                        &name, &date, &venue, &url, &memo,
                                                        !completed,
                                                    )
                                                    .is_ok()
                                                {
                                                    this.schedule_autosave(cx);
                                                }
                                                cx.notify();
                                            })),
                                        )
                                        .child(btn("btn-close-ev-meta", "閉じる").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.show_event_meta_form = false;
                                                cx.notify();
                                            }),
                                        )),
                                )
                                .child(if self.state.confirm_delete_event {
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(btn_danger("btn-confirm-del-ev", "本当にイベントを退避削除").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                match this.state.delete_current_event() {
                                                    Ok(dir) => {
                                                        this.show_event_meta_form = false;
                                                        this.sync_event_meta_inputs(cx);
                                                        this.sync_circle_inputs(cx);
                                                        this.state.set_info(format!(
                                                            "イベント {dir} をバックアップ領域へ退避しました"
                                                        ));
                                                    }
                                                    Err(e) => this.state.set_error(format!("削除失敗: {e}")),
                                                }
                                                cx.notify();
                                            }),
                                        ))
                                        .child(btn("btn-cancel-del-ev", "取消").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.state.confirm_delete_event = false;
                                                cx.notify();
                                            }),
                                        ))
                                } else {
                                    div().child(btn_danger("btn-del-ev", "イベント削除...").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.state.confirm_delete_event = true;
                                            cx.notify();
                                        }),
                                    ))
                                }),
                        ),
                )
            })
            .when_some(self.state.banner.clone(), |el, banner| {
                let color = if banner.is_error {
                    rgb(DANGER)
                } else {
                    rgb(SUCCESS)
                };
                el.child(
                    div()
                        .mx_3()
                        .mb_2()
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(color.opacity(0.16))
                        .border_1()
                        .border_color(color.opacity(0.6))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_xs().text_color(rgb(TEXT_PRIMARY)).child(banner.text))
                        .child(
                            div()
                                .id("btn-dismiss-banner")
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.banner = None;
                                    cx.notify();
                                }))
                                .child("✕"),
                        ),
                )
            })
    }

    /// 全タブ共通の折りたたみ式・色分けログドロワー。
    fn render_log_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let history_lines = if self.log_drawer_expanded {
            self.state.reprocess_history_lines(40)
        } else {
            Vec::new()
        };
        div()
            .min_h(gpui::rems(4.5))
            .w_full()
            .flex_none()
            .bg(rgb(BG_SURFACE))
            .border_t_1()
            .border_color(rgb(BORDER_SUBTLE))
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .px_3()
                    .py(px(4.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .id("btn-toggle-log-drawer")
                            .flex_1()
                            .min_w_0()
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap_2()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.log_drawer_expanded = !this.log_drawer_expanded;
                                if this.log_drawer_expanded {
                                    this.state.refresh_queue();
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT_SECONDARY))
                                    .child(if self.log_drawer_expanded {
                                        "▼ 結果ログ"
                                    } else {
                                        "▶ 結果ログ"
                                    }),
                            )
                            .child(div().text_sm().underline().child("再処理履歴を表示")),
                    ),
            )
            .when(self.log_drawer_expanded, |el| {
                let logs = self.state.queue_logs.clone();
                el.child(
                    div()
                        .id("log-drawer-scroll")
                        .w_full()
                        .h(px(190.0))
                        .overflow_y_scroll()
                        .px_3()
                        .py_2()
                        .bg(rgb(BG_BASE))
                        .border_t_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .when(logs.is_empty() && history_lines.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child("ログはまだありません"),
                            )
                        })
                        .children(
                            logs.into_iter()
                                .rev()
                                .take(80)
                                .map(|(jid, _at, level, msg)| {
                                    let lvl_color = match level.as_str() {
                                        "error" => rgb(DANGER),
                                        "warn" => rgb(WARNING),
                                        _ => rgb(SUCCESS),
                                    };
                                    div()
                                        .text_xs()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_color(lvl_color)
                                                .child(format!("[#{jid} {level}]")),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_color(rgb(TEXT_PRIMARY))
                                                .child(msg),
                                        )
                                }),
                        )
                        .when(!history_lines.is_empty(), |d| {
                            d.child(
                                div()
                                    .mt_2()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT_SECONDARY))
                                    .child("X URL 再処理履歴"),
                            )
                            .children(history_lines.into_iter().map(|(state, line)| {
                                let color = match state {
                                    ReprocessState::Succeeded => rgb(SUCCESS),
                                    ReprocessState::Failed => rgb(DANGER),
                                    ReprocessState::Running => rgb(ACCENT),
                                    ReprocessState::Accepted => rgb(WARNING),
                                };
                                div().text_xs().text_color(color).child(line)
                            }))
                        }),
                )
            })
    }

    fn render_help_popover(&self, id: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, body) = match id {
            "shortcuts" => (
                "キーボードショートカット",
                "Alt+1〜6: タブ切替 / Ctrl+Tab: 次タブ / Tab・Shift+Tab: フォーカス移動 / Ctrl+S: 保存 / F5: 再読込 / F2: イベント編集 / Esc: 閉じる",
            ),
            _ => ("ヘルプ", id),
        };
        div()
            .id("help-popover-backdrop")
            .absolute()
            .inset_0()
            .bg(rgb(BG_OVERLAY_BACKDROP).opacity(0.25))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.open_help_popover = None;
                cx.notify();
            }))
            .child(
                div()
                    .id("help-popover-card")
                    .absolute()
                    .top(px(52.0))
                    .right(px(24.0))
                    .w(px(360.0))
                    .p_3()
                    .rounded_md()
                    .bg(rgb(BG_ELEVATED))
                    .border_1()
                    .border_color(rgb(BORDER_STRONG))
                    .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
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
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .id("btn-close-help-popover")
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(rgb(TEXT_SECONDARY))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.state.open_help_popover = None;
                                        cx.notify();
                                    }))
                                    .child("✕"),
                            ),
                    )
                    .child(div().text_xs().text_color(rgb(TEXT_SECONDARY)).child(body)),
            )
    }

    fn render_context_menu(
        &self,
        menu: ContextMenuState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (x, y) = (menu.x, menu.y);
        div()
            .id("context-menu-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.state.context_menu = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.state.context_menu = None;
                    cx.notify();
                }),
            )
            .child(
                gpui::anchored()
                    .position(point(px(x), px(y)))
                    .snap_to_window()
                    .child(
                        div()
                            .id("context-menu-popup")
                            .min_w(gpui::rems(9.))
                            .shadow_xl()
                            .py_1()
                            .rounded_lg()
                            .bg(rgb(BG_ELEVATED))
                            .border_1()
                            .border_color(rgb(BORDER_STRONG))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, _, _, cx| cx.stop_propagation()),
                            )
                            .flex()
                            .flex_col()
                            .when_some(menu.title, |d, title| {
                                d.child(
                                    div()
                                        .px_3()
                                        .py(px(4.0))
                                        .border_b_1()
                                        .border_color(rgb(BORDER_SUBTLE))
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child(title),
                                )
                            })
                            .children(menu.items.into_iter().enumerate().map(|(i, item)| {
                                let action = item.action;
                                let danger = item.danger;
                                div()
                                    .id(("ctx-menu-item", i))
                                    .px_3()
                                    .py_1p5()
                                    .cursor_pointer()
                                    .text_sm()
                                    .text_color(if danger {
                                        rgb(0xef4444)
                                    } else {
                                        rgb(TEXT_PRIMARY)
                                    })
                                    .hover(|s| s.bg(rgb(BG_HOVER)))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.execute_context_menu_action(
                                            action.clone(),
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(item.label)
                            })),
                    ),
            )
    }

    fn render_priority_dropdown(
        &self,
        dd: PriorityDropdownState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (x, y) = (dd.x, dd.y);
        let circle_index = dd.circle_index;
        div()
            .id("priority-dropdown-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.state.priority_dropdown = None;
                    cx.notify();
                }),
            )
            .child(
                gpui::anchored()
                    .position(point(px(x), px(y)))
                    .snap_to_window()
                    .child(
                        div()
                            .id("priority-dropdown-popup")
                            .w(px(150.0))
                            .py_1()
                            .rounded_md()
                            .bg(rgb(BG_ELEVATED))
                            .border_1()
                            .border_color(rgb(BORDER_STRONG))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, _, _, cx| cx.stop_propagation()),
                            )
                            .flex()
                            .flex_col()
                            .children(PRIORITY_OPTIONS.iter().enumerate().map(|(i, opt)| {
                                let val = opt.value;
                                div()
                                    .id(("prio-dd-opt", i))
                                    .px_2()
                                    .py(px(5.0))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_xs()
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .hover(|s| s.bg(rgb(BG_HOVER)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.state.priority_dropdown = None;
                                        if this.state.set_circle_priority(circle_index, val) {
                                            this.schedule_autosave(cx);
                                        }
                                        cx.notify();
                                    }))
                                    .child(div().w(px(10.0)).h(px(10.0)).rounded_full().bg(
                                        crate::theme::priority_color_rgb(
                                            &self.state.desktop_config,
                                            opt.value,
                                        ),
                                    ))
                                    .child(format!("{}: {}", i + 1, opt.label))
                            }))
                            .child(
                                div()
                                    .id("prio-dd-clear")
                                    .px_2()
                                    .py(px(5.0))
                                    .cursor_pointer()
                                    .border_t_1()
                                    .border_color(rgb(BORDER_SUBTLE))
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .hover(|s| s.bg(rgb(BG_HOVER)).text_color(rgb(TEXT_PRIMARY)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.state.priority_dropdown = None;
                                        if this.state.clear_circle_priority(circle_index) {
                                            this.schedule_autosave(cx);
                                        }
                                        cx.notify();
                                    }))
                                    .child("未設定に戻す"),
                            ),
                    ),
            )
    }
}

impl Render for EventAutoPinApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        const ZOOM: [f32; 12] = [0.5, 0.67, 0.75, 0.8, 0.9, 1., 1.1, 1.2, 1.33, 1.5, 1.75, 2.];
        crate::theme::set_light(self.light_theme());
        window.set_rem_size(px(16. * ZOOM[self.zoom_index]));
        let content: gpui::AnyElement = match self.state.active_tab {
            ActiveTab::Queue => views::queue::render(self, window, cx).into_any_element(),
            ActiveTab::Circles => views::circles::render(self, window, cx).into_any_element(),
            ActiveTab::Map => views::map::render(self, window, cx).into_any_element(),
            ActiveTab::History => views::history::render(self, window, cx).into_any_element(),
            ActiveTab::Mobile => views::mobile::render(self, window, cx).into_any_element(),
            ActiveTab::Settings => views::settings::render(self, window, cx).into_any_element(),
            ActiveTab::CatalogNotices => {
                views::catalog_notices::render(self, window, cx).into_any_element()
            }
        };

        let _ = CircleFilter::ALL; // keep import active for subviews

        div()
            .relative()
            .size_full()
            .font(gpui::Font {
                fallbacks: Some(gpui::FontFallbacks(std::sync::Arc::new(vec![
                    "Meiryo".into(),
                ]))),
                ..gpui::font(FONT_UI)
            })
            .text_sm()
            .line_height(gpui::rems(1.25))
            .capture_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                if !ev.keystroke.modifiers.control || this.state.viewer.is_some() {
                    return;
                }
                this.zoom_index = match ev.keystroke.key.as_str() {
                    "=" | "+" => (this.zoom_index + 1).min(ZOOM.len() - 1),
                    "-" => this.zoom_index.saturating_sub(1),
                    "0" => 7,
                    _ => return,
                };
                cx.stop_propagation();
                cx.notify();
            }))
            .child({
                let app = cx.weak_entity();
                gpui::canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        window.on_mouse_event(move |ev: &gpui::ScrollEvent, phase, _, cx| {
                            if phase.capture() && ev.modifiers.control {
                                let _ = app.update(cx, |this, cx| {
                                    if this.state.viewer.is_some()
                                        || this.state.active_tab == ActiveTab::Map
                                    {
                                        return;
                                    }
                                    let dy = ev.delta.pixel_delta(px(20.)).y;
                                    if dy == px(0.) {
                                        return;
                                    }
                                    this.zoom_index = if dy > px(0.) {
                                        (this.zoom_index + 1).min(ZOOM.len() - 1)
                                    } else {
                                        this.zoom_index.saturating_sub(1)
                                    };
                                    cx.stop_propagation();
                                    cx.notify();
                                });
                            }
                        });
                    },
                )
                .absolute()
                .inset_0()
            })
            .bg(rgb(BG_BASE))
            .text_color(rgb(TEXT_PRIMARY))
            .track_focus(&self.focus_handle)
            .when(self.state.priority_dropdown.is_some(), |d| {
                d.key_context("PriorityDropdown")
            })
            .on_key_down(cx.listener(crate::image_paste::handle_key))
            .on_action(cx.listener(Self::on_save_action))
            .on_action(cx.listener(Self::on_close_overlay))
            .on_action(cx.listener(Self::on_reload_action))
            .on_action(cx.listener(Self::on_viewer_prev))
            .on_action(cx.listener(Self::on_viewer_next))
            .on_action(cx.listener(Self::on_tab_1))
            .on_action(cx.listener(Self::on_tab_2))
            .on_action(cx.listener(Self::on_tab_3))
            .on_action(cx.listener(Self::on_tab_4))
            .on_action(cx.listener(Self::on_tab_5))
            .on_action(cx.listener(Self::on_tab_6))
            .on_action(cx.listener(Self::on_next_tab))
            .on_action(cx.listener(Self::on_prev_tab))
            .on_action(cx.listener(Self::on_focus_next))
            .on_action(cx.listener(Self::on_focus_prev))
            .on_action(cx.listener(Self::on_run_pipeline))
            .on_action(cx.listener(Self::on_circle_prev))
            .on_action(cx.listener(Self::on_circle_next))
            .on_action(cx.listener(Self::on_toggle_circle_expand))
            .on_action(cx.listener(Self::on_rename_selected_event))
            .on_action(cx.listener(Self::on_delete_selected_event))
            .on_action(cx.listener(Self::on_priority_pick_1))
            .on_action(cx.listener(Self::on_priority_pick_2))
            .on_action(cx.listener(Self::on_priority_pick_3))
            .on_action(cx.listener(Self::on_priority_pick_4))
            .flex()
            .flex_row()
            .child(self.render_sidebar(cx))
            .when(!self.sidebar_collapsed, |el| {
                el.child(crate::scrollbar::render(self.sidebar_scroll.clone(), cx))
            })
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(self.render_top_bar(cx))
                    .child(div().flex_1().min_h_0().overflow_hidden().child(content))
                    .child(self.render_log_drawer(cx)),
            )
            .when(self.state.active_tab == ActiveTab::Circles, |el| {
                el.child(crate::scrollbar::render(
                    self.circle_scroll.0.borrow().base_handle.clone(),
                    cx,
                ))
            })
            .when(self.state.active_tab == ActiveTab::Settings, |el| {
                el.child(crate::scrollbar::render(self.settings_scroll.clone(), cx))
            })
            .when(self.sort_open, |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .id("sort-dismiss")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.sort_open = false;
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(self.sort_bounds.get().bottom())
                                .left(self.sort_bounds.get().left())
                                .w(self.sort_bounds.get().size.width)
                                .bg(rgb(BG_ELEVATED))
                                .occlude()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .children(EventSortOrder::ALL.into_iter().map(|order| {
                                    div()
                                        .id(("ev-sort", order as usize))
                                        .px_2()
                                        .py_1()
                                        .text_xs()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(BG_HOVER)))
                                        .child(order.label())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.set_event_sort(order);
                                            this.sort_open = false;
                                            cx.notify();
                                        }))
                                })),
                        ),
                )
            })
            .when(self.state.viewer.is_some(), |el| {
                el.child(views::image_viewer::render(self, window, cx))
            })
            .when_some(self.state.priority_dropdown, |el, dd| {
                el.child(self.render_priority_dropdown(dd, cx))
            })
            .when_some(self.state.context_menu.clone(), |el, menu| {
                el.child(self.render_context_menu(menu, cx))
            })
            .when_some(self.state.open_help_popover, |el, id| {
                el.child(self.render_help_popover(id, cx))
            })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[gpui::test]
    fn switching_circles_clears_previous_reprocess_url(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().expect("作業領域");
        let mut state = AppState::load(dir.path().to_path_buf());
        state
            .create_new_event("即売会", "", "", "")
            .expect("イベント");
        state.add_circle("A", "", "").expect("サークルA");
        let url = "https://x.com/example/status/123";
        state
            .update_circle_fields(0, "A", "", "", "", "", "", url)
            .expect("メモ");
        state.add_circle("B", "", "").expect("サークルB");
        let (view, cx) = cx.add_window_view(move |_, cx| EventAutoPinApp::with_state(state, cx));
        view.update(cx, |app, cx| {
            app.select_circle_index(0, cx);
            assert_eq!(app.reprocess_url_input.read(cx).text(), url);
            app.select_circle_index(1, cx);
            assert!(app.reprocess_url_input.read(cx).text().is_empty());
        });
    }

    #[gpui::test]
    fn tab_shortcuts_and_escape_hierarchy_work(cx: &mut gpui::TestAppContext) {
        cx.update(bind_app_keys);
        let dir = tempfile::tempdir().expect("作業領域");
        let state = AppState::load(dir.path().to_path_buf());
        let (view, cx) = cx.add_window_view(move |_, cx| EventAutoPinApp::with_state(state, cx));
        let focus = view.read_with(cx, |app, _| app.focus_handle.clone());
        cx.update(|window, cx| window.focus(&focus, cx));

        view.read_with(cx, |app, _| {
            assert_eq!(app.state.active_tab, ActiveTab::Queue);
        });

        cx.dispatch_action(Tab2);
        view.read_with(cx, |app, _| {
            assert_eq!(app.state.active_tab, ActiveTab::Circles);
        });

        cx.dispatch_action(NextTab);
        view.read_with(cx, |app, _| {
            assert_eq!(app.state.active_tab, ActiveTab::Map);
        });

        // Escape の優先順位: ヘルプ → コンテキストメニュー → 優先度ドロップダウン → マップ配置モード
        view.update(cx, |app, cx| {
            app.state.map_mode = MapMode::PlacePin;
            app.open_priority_dropdown(0, (10.0, 10.0), cx);
            app.state.context_menu = Some(ContextMenuState {
                x: 20.0,
                y: 20.0,
                title: None,
                items: Vec::new(),
            });
            app.state.open_help_popover = Some("shortcuts");
        });

        cx.dispatch_action(CloseOverlay);
        view.read_with(cx, |app, _| {
            assert!(app.state.open_help_popover.is_none());
            assert!(app.state.context_menu.is_some());
        });

        cx.dispatch_action(CloseOverlay);
        view.read_with(cx, |app, _| {
            assert!(app.state.context_menu.is_none());
            assert!(app.state.priority_dropdown.is_some());
        });

        cx.dispatch_action(CloseOverlay);
        view.read_with(cx, |app, _| {
            assert!(app.state.priority_dropdown.is_none());
            assert_eq!(app.state.map_mode, MapMode::PlacePin);
        });

        cx.dispatch_action(CloseOverlay);
        view.read_with(cx, |app, _| {
            assert_eq!(app.state.map_mode, MapMode::SelectPin);
        });
    }
}
