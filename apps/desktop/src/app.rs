//! Event AutoPin GPUI ルートビュー・入力制御・バックグラウンド画像読み込み。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    App, Bounds, Context, Entity, FocusHandle, Focusable, IntoElement, KeyBinding, Pixels, Render,
    ScrollHandle, Window, actions, div, point, prelude::*, px, rgb,
};

use crate::features::anchored_offset;

use crate::image_cache::{DecodedImage, ImageEntry, ImageStore, decode_to_render_image};
use crate::state::{ActiveTab, AppState, CircleFilter, ViewerImage};
use crate::text_input::{self, TextInput, TextInputEvent};
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_SELECTED, BG_SURFACE, BORDER_STRONG, BORDER_SUBTLE,
    DANGER, FONT_UI, SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn,
    btn_danger, btn_primary,
};
use crate::views;

actions!(
    eap_app,
    [SaveEvent, CloseOverlay, ReloadAll, ViewerPrev, ViewerNext]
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
        // 文字入力は "EapTextInput" の文脈で ←→ を使うので、ここは画像ビューアを開いているときだけ働く。
        KeyBinding::new("left", ViewerPrev, None),
        KeyBinding::new("right", ViewerNext, None),
    ]);
}

pub struct EventAutoPinApp {
    pub focus_handle: FocusHandle,
    pub state: AppState,
    pub images: ImageStore,
    pub last_map_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    pub show_new_event_form: bool,
    pub show_add_circle_form: bool,
    pub show_event_meta_form: bool,
    confirm_discard_reload: bool,
    pub worker_concurrency: usize,

    // 入力フィールド（GPUI Entity<TextInput>）
    pub event_search_input: Entity<TextInput>,
    pub circle_search_input: Entity<TextInput>,
    pub history_search_input: Entity<TextInput>,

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
    pub viewer_scroll: ScrollHandle,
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
            cx.new(|cx| TextInput::new("過去出展検索（サークル名・ペンネーム・頒布物名）", cx));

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
        cx.subscribe(&history_search_input, |this, _, ev: &TextInputEvent, cx| {
            if let TextInputEvent::Submitted(query) = ev {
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
            TextInput::new("OCRモデル名", cx)
                .with_value(state.desktop_config.unlimited_ocr_model.clone())
        });
        let cfg_yaml_patch_input =
            cx.new(|cx| TextInput::new("YAML 追記/更新パッチ (例: days_before: 14)", cx));
        let cfg_foam_input = cx.new(|cx| {
            TextInput::new("感想フォルダ（Foam の Inbox。空欄で未設定）", cx)
                .with_value(state.desktop_config.foam_dir.clone())
        });

        let env_openai_input = cx.new(|cx| {
            TextInput::new("OPENAI_API_KEY", cx)
                .masked(true)
                .with_value(state.env_keys.openai_api_key.clone())
        });
        let env_gemini_input = cx.new(|cx| {
            TextInput::new("GEMINI_API_KEY", cx)
                .masked(true)
                .with_value(state.env_keys.gemini_api_key.clone())
        });
        let env_anthropic_input = cx.new(|cx| {
            TextInput::new("ANTHROPIC_API_KEY", cx)
                .masked(true)
                .with_value(state.env_keys.anthropic_api_key.clone())
        });
        let env_xai_input = cx.new(|cx| {
            TextInput::new("XAI_API_KEY", cx)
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
            last_map_bounds: Arc::new(Mutex::new(None)),
            show_new_event_form: false,
            show_add_circle_form: false,
            show_event_meta_form: false,
            confirm_discard_reload: false,
            worker_concurrency: 2,
            event_search_input,
            circle_search_input,
            history_search_input,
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
            viewer_scroll: ScrollHandle::new(),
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
        cx.subscribe(
            &app.circle_genre_input,
            |this, _, ev: &TextInputEvent, cx| {
                if let TextInputEvent::Submitted(_) = ev {
                    this.save_genre_from_input(cx);
                }
            },
        )
        .detach();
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
        if !self.state.viewer_step(direction) {
            self.state.set_info(if direction >= 0 {
                "これが最後の画像です"
            } else {
                "これが最初の画像です"
            });
        } else {
            self.viewer_scroll.set_offset(point(px(0.0), px(0.0)));
            self.sync_circle_inputs(cx);
        }
        cx.notify();
    }

    fn on_viewer_prev(&mut self, _: &ViewerPrev, _window: &mut Window, cx: &mut Context<Self>) {
        if self.state.viewer.is_some() {
            self.viewer_step(-1, cx);
        } else {
            cx.propagate();
        }
    }

    fn on_viewer_next(&mut self, _: &ViewerNext, _window: &mut Window, cx: &mut Context<Self>) {
        if self.state.viewer.is_some() {
            self.viewer_step(1, cx);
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
        if let Some(loaded) = &self.state.current_event {
            let ev = loaded.document.event();
            let name = ev.text("name").to_string();
            let date = ev.text("date").to_string();
            let venue = ev.text("venue").to_string();
            let url = ev.text("event_url").to_string();
            let memo = ev.text("memo").to_string();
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
        self.state.crawl_form(
            self.crawl_url_input.read(cx).text(),
            self.crawl_output_input.read(cx).text(),
            self.crawl_date_input.read(cx).text(),
            self.crawl_days_before_input.read(cx).text(),
            self.crawl_days_after_input.read(cx).text(),
        )
    }

    pub fn sync_circle_inputs(&mut self, cx: &mut Context<Self>) {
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
    }

    pub fn sync_settings_inputs(&mut self, cx: &mut Context<Self>) {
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

    pub fn select_event_index(&mut self, index: usize, cx: &mut Context<Self>) {
        match self.state.select_event(index) {
            Ok(()) => {
                self.confirm_discard_reload = false;
                self.sync_event_meta_inputs(cx);
                self.sync_circle_inputs(cx);
                self.state.banner = None;
            }
            Err(e) => self.state.set_error(format!("イベント読込エラー: {e}")),
        }
        cx.notify();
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
            self.state
                .open_viewer(title.clone(), vec![ViewerImage { label: title, path }], 0);
            cx.notify();
        }
    }

    fn save_event(&mut self, cx: &mut Context<Self>) {
        match self.state.save_current_event() {
            Ok(written) => {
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

    fn on_close_overlay(&mut self, _: &CloseOverlay, _window: &mut Window, cx: &mut Context<Self>) {
        if self.state.viewer.is_some() {
            self.state.close_viewer();
            cx.notify();
        } else if self.show_new_event_form || self.show_add_circle_form || self.show_event_meta_form
        {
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

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                    || ev.entry.dir_name.to_lowercase().contains(&query)
            })
            .collect();

        div()
            .w(px(270.0))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(BG_SURFACE))
            .border_r_1()
            .border_color(rgb(BORDER_SUBTLE))
            .child(
                div()
                    .p_3()
                    .border_b_1()
                    .border_color(rgb(BORDER_SUBTLE))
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
                                    .text_base()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .child("Event AutoPin"),
                            )
                            .child(btn_primary("btn-new-event-toggle", "+ 新規").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.show_new_event_form = !this.show_new_event_form;
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(self.event_search_input.clone())
                    .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
                        "イベント {} / {} 件",
                        filtered.len(),
                        self.state.events.len()
                    ))),
            )
            .when(self.show_new_event_form, |el| {
                el.child(
                    div()
                        .p_3()
                        .bg(rgb(BG_ELEVATED))
                        .border_b_1()
                        .border_color(rgb(BORDER_STRONG))
                        .flex()
                        .flex_col()
                        .gap_2()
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
                                .gap_2()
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
                    .id("event-list-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(filtered.into_iter().map(|(orig_idx, ev)| {
                        let selected = self.state.selected_event_index == Some(orig_idx);
                        div()
                            .id(("ev-row", orig_idx))
                            .p_2()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(if selected {
                                rgb(BG_SELECTED)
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
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_event_index(orig_idx, cx);
                            }))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(rgb(TEXT_PRIMARY))
                                            .overflow_hidden()
                                            .child(ev.name.clone()),
                                    )
                                    .when(ev.completed, |d| d.child(badge("済", rgb(SUCCESS)))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_xs()
                                    .text_color(rgb(TEXT_SECONDARY))
                                    .child(if ev.date.is_empty() {
                                        "日付未設定".to_string()
                                    } else {
                                        ev.date.clone()
                                    })
                                    .child(format!(
                                        "{}件 / ピン{} / 買{}",
                                        ev.circles_count, ev.pins_count, ev.bought_count
                                    )),
                            )
                    })),
            )
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current_title = self
            .state
            .current_event
            .as_ref()
            .map(|ev| {
                let n = ev.document.event_name();
                if n.is_empty() {
                    ev.entry.dir_name.clone()
                } else {
                    n.to_string()
                }
            })
            .unwrap_or_else(|| "イベント未選択".into());

        div()
            .w_full()
            .px_4()
            .py_2()
            .bg(rgb(BG_SURFACE))
            .border_b_1()
            .border_color(rgb(BORDER_SUBTLE))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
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
                                    .text_base()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .child(current_title),
                            )
                            .when(self.state.dirty, |d| d.child(badge("未保存", rgb(WARNING))))
                            .when(!self.state.extras.foreign_instances.is_empty(), |d| {
                                d.child(badge("別の Event AutoPin が起動中", rgb(DANGER)))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(self.state.current_event.is_some(), |d| {
                                d.child(btn("btn-event-meta", "イベント情報").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.show_event_meta_form = !this.show_event_meta_form;
                                        if this.show_event_meta_form {
                                            this.sync_event_meta_inputs(cx);
                                        }
                                        cx.notify();
                                    }),
                                ))
                            })
                            .child(btn_primary("btn-save", "保存 (Ctrl+S)").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.save_event(cx);
                                }),
                            ))
                            .child(if self.confirm_discard_reload && self.state.dirty {
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(btn_danger("btn-reload-discard", "変更を破棄して再読込").on_click(
                                        cx.listener(|this, _, _, cx| this.reload_from_disk(cx)),
                                    ))
                                    .child(btn("btn-reload-cancel", "取消").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.confirm_discard_reload = false;
                                            this.state.banner = None;
                                            cx.notify();
                                        }),
                                    ))
                            } else {
                                div().child(btn("btn-reload", "再読込 (F5)").on_click(
                                    cx.listener(|this, _, _, cx| this.request_reload(cx)),
                                ))
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(ActiveTab::ALL.into_iter().map(|tab| {
                        let active = self.state.active_tab == tab;
                        div()
                            .id(("tab", tab as usize))
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .text_sm()
                            .font_weight(if active {
                                gpui::FontWeight::SEMIBOLD
                            } else {
                                gpui::FontWeight::NORMAL
                            })
                            .bg(if active {
                                rgb(ACCENT)
                            } else {
                                rgb(BG_ELEVATED)
                            })
                            .text_color(if active {
                                rgb(0xffffff)
                            } else {
                                rgb(TEXT_SECONDARY)
                            })
                            .hover(|s| {
                                if active {
                                    s
                                } else {
                                    s.bg(rgb(BG_HOVER)).text_color(rgb(TEXT_PRIMARY))
                                }
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state.active_tab = tab;
                                if tab == ActiveTab::Queue {
                                    this.state.refresh_queue();
                                } else if tab == ActiveTab::Settings {
                                    this.state.reload_settings();
                                    this.sync_settings_inputs(cx);
                                }
                                cx.notify();
                            }))
                            .child(tab.label())
                    })),
            )
            .when(self.show_event_meta_form && self.state.current_event.is_some(), |el| {
                let completed = self
                    .state
                    .current_event
                    .as_ref()
                    .and_then(|ev| ev.document.event().get("completed").and_then(serde_json::Value::as_bool))
                    .unwrap_or(false);
                el.child(
                    div()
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
                                        .child(btn_primary("btn-apply-ev-meta", "イベント情報を反映").on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                let name = this.edit_event_name.read(cx).text().to_string();
                                                let date = this.edit_event_date.read(cx).text().to_string();
                                                let venue = this.edit_event_venue.read(cx).text().to_string();
                                                let url = this.edit_event_url.read(cx).text().to_string();
                                                let memo = this.edit_event_memo.read(cx).text().to_string();
                                                match this.state.update_current_event_meta(
                                                    &name, &date, &venue, &url, &memo, completed,
                                                ) {
                                                    Ok(()) => {
                                                        this.show_event_meta_form = false;
                                                        this.state.set_info("イベント情報を更新しました（Ctrl+Sで保存）");
                                                    }
                                                    Err(e) => this.state.set_error(format!("{e}")),
                                                }
                                                cx.notify();
                                            }),
                                        ))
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
                                                let name = this.edit_event_name.read(cx).text().to_string();
                                                let date = this.edit_event_date.read(cx).text().to_string();
                                                let venue = this.edit_event_venue.read(cx).text().to_string();
                                                let url = this.edit_event_url.read(cx).text().to_string();
                                                let memo = this.edit_event_memo.read(cx).text().to_string();
                                                let _ = this.state.update_current_event_meta(
                                                    &name, &date, &venue, &url, &memo, !completed,
                                                );
                                                cx.notify();
                                            })),
                                        ),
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
}

impl Render for EventAutoPinApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content: gpui::AnyElement = match self.state.active_tab {
            ActiveTab::Circles => views::circles::render(self, window, cx).into_any_element(),
            ActiveTab::Map => views::map::render(self, window, cx).into_any_element(),
            ActiveTab::History => views::history::render(self, window, cx).into_any_element(),
            ActiveTab::Queue => views::queue::render(self, window, cx).into_any_element(),
            ActiveTab::Mobile => views::mobile::render(self, window, cx).into_any_element(),
            ActiveTab::Settings => views::settings::render(self, window, cx).into_any_element(),
        };

        let _ = CircleFilter::ALL; // keep import active for subviews

        div()
            .relative()
            .size_full()
            .font_family(FONT_UI)
            .bg(rgb(BG_BASE))
            .text_color(rgb(TEXT_PRIMARY))
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_save_action))
            .on_action(cx.listener(Self::on_close_overlay))
            .on_action(cx.listener(Self::on_reload_action))
            .on_action(cx.listener(Self::on_viewer_prev))
            .on_action(cx.listener(Self::on_viewer_next))
            .flex()
            .flex_row()
            .child(self.render_sidebar(cx))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(self.render_top_bar(cx))
                    .child(div().flex_1().min_h_0().overflow_hidden().child(content)),
            )
            .when(self.state.viewer.is_some(), |el| {
                el.child(views::image_viewer::render(self, cx))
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
}
