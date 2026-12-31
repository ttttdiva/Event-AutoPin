//! タブ 1: クロール実行（旧 UI の Step 1〜4 パネル構成＋永続 SQLite キュー＋色分けログ表示）。

use std::path::Path;
use std::sync::atomic::Ordering;

use crate::theme::rgb;
use chrono::{Duration, Utc};
use eap_core::llm_settings::{PROVIDERS, ROLES, Which, model_suggestions};
use eap_core::reprocess_history::ReprocessState;
use eap_pipeline::crawl::{
    CrawlForm, CrawlOptions, DEFAULT_DAYS_AFTER, DEFAULT_DAYS_BEFORE, MAX_DAYS, parse_event_date,
    parse_urls,
};
use eap_pipeline::queue::Kind;
use eap_store::config_store::ConfigStore;
use gpui::{Context, Div, IntoElement, Stateful, Window, div, prelude::*, px};
use serde_json::json;

use crate::app::EventAutoPinApp;
use crate::state::ActiveTab;
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_SELECTED, BG_SURFACE, BORDER_SUBTLE, DANGER,
    SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, job_state_color, panel,
};
use eap_core::config::EventSource;
use gpui::{App, Entity, MouseButton, linear_color_stop, linear_gradient, relative};

// 旧版の CSS px を一覧と同じ表示倍率で描く。
fn css_px(value: f32) -> gpui::Rems {
    gpui::rems(value / 16.)
}

const PANEL: u32 = 0x0d1724;
const TOP: u32 = 0x182534;
const BORDER: u32 = 0x33475d;
const INNER: u32 = 0x101c2b;

// 0.1.54 の index.html の viewBox・線幅・パスをそのまま使用する。
#[derive(Clone, Copy)]
enum Icon {
    Play,
    Folder,
    Save,
    Layers,
    Calendar,
    Edit,
    Photo,
    Search,
    Refresh,
    Backup,
    Tree,
    Pin,
    Document,
    Gear,
    Check,
    Trash,
}
fn icon(kind: Icon, side: f32) -> impl IntoElement {
    let path = match kind {
        Icon::Play => r#"<path d="m8 4 13 8-13 8Z" />"#,
        Icon::Folder => r#"<path d="M3 7V4h6l3 3h9v13H3Z" />"#,
        Icon::Save => r#"<path d="M4 3h13l4 4v14H3V3Z" /> <path d="M7 3v6h10V3M7 21v-8h10v8" />"#,
        Icon::Layers => r#"<path d="m12 3 10 5-10 5L2 8Zm-10 9 10 5 10-5M2 16l10 5 10-5" />"#,
        Icon::Calendar => {
            r#"<rect x="3" y="5" width="18" height="16" rx="2" /> <path d="M7 2v6m10-6v6M3 11h18" />"#
        }
        Icon::Edit => r#"<path d="m4 16 12-12 4 4L8 20H4Zm10-10 4 4" />"#,
        Icon::Photo => {
            r#"<rect x="3" y="3" width="18" height="18" rx="2" /> <circle cx="8" cy="8" r="1" /> <path d="m3 17 5-5 4 4 4-6 5 7" />"#
        }
        Icon::Search => r#"<circle cx="10" cy="10" r="7" /> <path d="m15 15 7 7" />"#,
        Icon::Refresh => {
            r#"<path d="M20 7v5h-5M4 17v-5h5M5 8a8 8 0 0 1 13-3l2 3M4 16l2 3a8 8 0 0 0 13-3"/>"#
        }
        Icon::Backup => {
            r#"<ellipse cx="12" cy="5" rx="9" ry="3" /> <path d="M3 5v14c0 4 18 4 18 0V5M3 12c0 4 18 4 18 0" />"#
        }
        Icon::Tree => {
            r#"<rect x="8" y="2" width="8" height="6" rx="1" /> <path d="M12 8v5M4 13h16M4 13v3m16-3v3" /> <rect x="1" y="16" width="6" height="5" rx="1" /> <rect x="17" y="16" width="6" height="5" rx="1" />"#
        }
        Icon::Pin => {
            r#"<path d="M19 9c0 6-7 13-7 13S5 15 5 9a7 7 0 0 1 14 0Z" /> <circle cx="12" cy="9" r="2" />"#
        }
        Icon::Document => r#"<path d="M5 2h9l5 5v15H5ZM14 2v6h5M8 12h8m-8 4h8" />"#,
        Icon::Gear => {
            r#"<path d="m9 3 1-2h4l1 2 3 2 2 1v4l-2 2v3l-2 3h-3l-3 2-3-2H4l-2-3v-3L1 10V6l3-1 2-2Z" /> <circle cx="11" cy="10" r="3" />"#
        }
        Icon::Check => r#"<path d="m5 12 5 5L21 6" />"#,
        Icon::Trash => r#"<path d="M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7m4-7v7"/>"#,
    };
    let fill = match kind {
        Icon::Play if side == 30. => "#e8e2ff",
        Icon::Play => "#ffffff",
        _ => "none",
    };
    let stroke = if matches!(kind, Icon::Refresh) {
        1.8
    } else {
        1.6
    };
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{side}" height="{side}" viewBox="0 0 24 24" fill="{fill}" stroke="#f3f4f6" stroke-width="{stroke}" stroke-linecap="round" stroke-linejoin="round">{path}</svg>"##
    );
    gpui::img(std::sync::Arc::new(gpui::Image::from_bytes(
        gpui::ImageFormat::Svg,
        svg.into_bytes(),
    )))
    .size(css_px(side))
    .flex_none()
}

fn gradient(angle: f32, a: u32, b: u32) -> gpui::Background {
    linear_gradient(
        angle,
        linear_color_stop(rgb(a), 0.),
        linear_color_stop(rgb(b), 1.),
    )
}
fn card() -> Div {
    div()
        .flex_none()
        .min_w_0()
        .rounded(css_px(10.))
        .border_1()
        .border_color(rgb(BORDER))
        .bg(gradient(135., TOP, PANEL))
        .px(css_px(12.))
        .py(css_px(11.))
        .flex()
        .flex_col()
        .gap(css_px(9.))
}
/// 実行欄を右クリックしたときだけ表示する操作項目。
fn command(id: impl Into<gpui::ElementId>, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .text_xs()
        .cursor_pointer()
        .text_color(rgb(ACCENT))
        .hover(|d| d.underline())
        .child(label)
}

fn action(id: &'static str, label: &'static str) -> Stateful<Div> {
    let graphic = match id {
        "btn-q-reset-form" => Some((Icon::Folder, 21.)),
        "btn-q-save" | "save-model-preset" | "save-preset" | "save-crawl-dialog" => {
            Some((Icon::Save, 21.))
        }
        "btn-q-presets" => Some((Icon::Layers, 21.)),
        "edit-event" => Some((Icon::Edit, 21.)),
        "common-prompt" => Some((Icon::Edit, 14.)),
        "btn-q-open-settings" => Some((Icon::Gear, 21.)),
        "btn-q-crawl" => Some((Icon::Play, 26.)),
        _ => None,
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .gap(css_px(8.))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded(css_px(7.))
        .bg(gradient(180., TOP, INNER))
        .text_size(css_px(13.))
        .line_height(css_px(18.2))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .px(css_px(12.))
        .py(css_px(8.))
        .cursor_pointer()
        .hover(move |s| {
            if id == "btn-q-crawl" {
                s.bg(gradient(180., 0xa67aff, 0x6b3aff))
            } else {
                s.border_color(rgb(0x9b83e7)).bg(rgb(0x1f2443))
            }
        })
        .when_some(graphic, |d, (glyph, side)| d.child(icon(glyph, side)))
        .child(label)
}

struct SourceRow {
    fields: [Entity<TextInput>; 4],
}
impl SourceRow {
    fn new(url: String, known: Option<&EventSource>, cx: &mut Context<EventAutoPinApp>) -> Self {
        let fields = [
            (
                "ソース",
                known.map(|s| s.name.clone()).unwrap_or_default(),
                false,
            ),
            ("https://…", url, false),
            (
                "https://…（複数行可）",
                known.map(|s| s.map_urls.join("\n")).unwrap_or_default(),
                true,
            ),
            (
                "追加プロンプト",
                known
                    .map(|s| s.catalog_additional_prompt.clone())
                    .unwrap_or_default(),
                true,
            ),
        ]
        .map(|(placeholder, value, multiline)| {
            let input = cx.new(|cx| {
                let input = TextInput::new(placeholder, cx)
                    .crawl_field()
                    .with_value(value);
                if multiline {
                    input.preserve_lines()
                } else {
                    input
                }
            });
            cx.subscribe(&input, |this, _, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Changed(_)) {
                    persist_sources(this, cx);
                }
                cx.notify()
            })
            .detach();
            input
        });
        Self { fields }
    }
}
#[derive(Default)]
pub(crate) struct CrawlUi {
    rows: Vec<SourceRow>,
    codex_models: Option<Vec<(String, String)>>,
    catalog_loaded: bool,
    probe_form: Option<(CrawlOptions, Vec<String>)>,
    scroll: gpui::ScrollHandle,
    tools: bool,
    presets: bool,
    details: Option<Option<usize>>,
    dialog_scroll: gpui::ScrollHandle,

    edit_event: Option<[Entity<TextInput>; 3]>,
    new_source: Option<[Entity<TextInput>; 4]>,
    prompt_draft: Option<Entity<TextInput>>,
    dialog_error: Option<String>,
    preset_name: Option<Entity<TextInput>>,
    preset_selected: String,
    prompt: Option<Entity<TextInput>>,
}
impl CrawlUi {
    pub(crate) fn source_error(&self, cx: &App) -> Option<String> {
        let mut seen = std::collections::HashSet::new();
        for (index, row) in self.rows.iter().enumerate() {
            let [name, url, maps, prompt] = row.fields.each_ref().map(|f| f.read(cx).text().trim());
            if self.rows.len() == 1 && [name, url, maps, prompt].iter().all(|s| s.is_empty()) {
                continue;
            }
            let (urls, invalid) = parse_urls(url);
            let reason = if urls.len() != 1 || !invalid.is_empty() || urls[0] != url {
                "URLはhttp(s)形式で指定してください"
            } else if !seen.insert(url) {
                "同じURLのソースは重複登録できません"
            } else if !parse_urls(maps).1.is_empty() {
                "マップURLはhttp(s)形式で指定してください"
            } else {
                continue;
            };
            return Some(format!(
                "未保存の入力があります：ソース{}: {reason}",
                index + 1
            ));
        }
        None
    }

    pub(crate) fn apply(&self, form: &mut CrawlForm, cx: &App) {
        if self.rows.is_empty() {
            return;
        }
        form.urls.clear();
        form.known_sources.clear();
        for row in &self.rows {
            let [name, url, maps, prompt] = row.fields.each_ref().map(|f| f.read(cx).text().trim());
            form.urls.push_str(url);
            form.urls.push(' ');
            for parsed in parse_urls(url).0 {
                let common = self
                    .prompt
                    .as_ref()
                    .map_or("", |p| p.read(cx).text().trim());
                form.known_sources.push(EventSource {
                    url: parsed,
                    name: name.into(),
                    map_urls: parse_urls(maps).0,
                    catalog_additional_prompt: [common, prompt]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n"),
                });
            }
        }
    }
}
fn persist_sources(app: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) {
    if app.crawl_ui.source_error(cx).is_some() {
        return;
    }
    let mut sources = Vec::new();
    let previous = app
        .state
        .current_event
        .as_ref()
        .and_then(|loaded| loaded.document.event().get("event_sources"))
        .and_then(|sources| sources.as_array());
    for row in &app.crawl_ui.rows {
        let [name, url, maps, prompt] = row.fields.each_ref().map(|f| f.read(cx).text().trim());
        let (urls, errors) = parse_urls(url);
        let (maps, invalid) = parse_urls(maps);
        if !errors.is_empty()
            || !invalid.is_empty()
            || urls.is_empty() && (!name.is_empty() || !maps.is_empty() || !prompt.is_empty())
        {
            return;
        }
        for url in urls {
            let mut source = previous
                .and_then(|rows| rows.iter().find(|item| item["url"] == url))
                .and_then(|row| row.as_object())
                .cloned()
                .unwrap_or_default();
            source.insert("url".into(), json!(url));
            source.insert("name".into(), json!(name));
            source.insert("map_urls".into(), json!(maps));
            source.insert("catalog_additional_prompt".into(), json!(prompt));
            sources.push(serde_json::Value::Object(source));
        }
    }
    if let Some(loaded) = app.state.current_event.as_mut() {
        let event = loaded.document.event_mut();
        event.set("event_sources", json!(sources));
        // 古いイベントで別名の URL 配列から削除済みソースが復活するのを防ぐ。
        if event.get("source_urls").is_some() {
            event.set(
                "source_urls",
                json!(sources.iter().map(|s| &s["url"]).collect::<Vec<_>>()),
            );
        }
        event.set(
            "event_urls",
            json!(sources.iter().map(|s| &s["url"]).collect::<Vec<_>>()),
        );
        app.state.dirty = true;
        app.schedule_autosave(cx);
    }
}
fn save_options(app: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) {
    if let Some(error) = app.crawl_ui.source_error(cx) {
        app.state.set_error(error);
        return;
    }
    let form = app.crawl_form(cx);
    let Some(before) = parse_days_input(&form.days_before, DEFAULT_DAYS_BEFORE) else {
        app.state.set_error("検索期間を確認してください");
        return;
    };
    let Some(after) = parse_days_input(&form.days_after, DEFAULT_DAYS_AFTER) else {
        app.state.set_error("検索期間を確認してください");
        return;
    };
    let options = &form.options;
    let mut settings = serde_json::Map::new();
    settings.extend([
        ("days_before".into(), json!(before)),
        ("days_after".into(), json!(after)),
        ("backup".into(), json!(options.backup)),
        (
            "regenerate_coordinates".into(),
            json!(options.regenerate_coordinates),
        ),
        ("verbose".into(), json!(options.verbose)),
        ("collect_catalogs".into(), json!(options.collect_catalogs)),
        (
            "enable_twitter_catalog".into(),
            json!(options.enable_twitter_catalog),
        ),
        (
            "skip_circle_images".into(),
            json!(options.skip_circle_images),
        ),
        ("use_grok_search".into(), json!(options.use_grok_search)),
        ("grok_search_mode".into(), json!(options.grok_search_mode)),
    ]);
    if !app.flush_autosave(cx) {
        return;
    }
    let mut roles = app.state.settings.roles.clone();
    for (draft, (primary, fallback)) in roles.iter_mut().zip(&app.role_model_inputs) {
        draft.set_model(Which::Primary, primary.read(cx).text());
        if draft.fallback_enabled {
            draft.set_model(Which::Fallback, fallback.read(cx).text());
        }
        if let Err(message) = draft.validate() {
            app.state.set_error(message);
            return;
        }
    }
    crate::views::settings::save_desktop_from_inputs(app, cx);
    if app.state.banner.as_ref().is_some_and(|b| b.is_error) {
        return;
    }
    let prompt = app
        .crawl_ui
        .prompt
        .as_ref()
        .map_or("", |i| i.read(cx).text())
        .to_owned();
    let mut sources = Vec::new();
    let mut map_urls = Vec::new();
    for (i, row) in app.crawl_ui.rows.iter().enumerate() {
        let [name, url, maps, extra] = row.fields.each_ref().map(|f| f.read(cx).text().trim());
        if url.is_empty() {
            continue;
        }
        let maps = parse_urls(maps).0;
        for map in &maps {
            if !map_urls.contains(map) {
                map_urls.push(map.clone());
            }
        }
        sources.push(json!({"name":if name.is_empty(){format!("ソース{}",i+1)}else{name.to_owned()},"url":url,"map_urls":maps,"catalog_additional_prompt":extra}));
    }
    let store = ConfigStore::new(app.state.root.config_yaml());
    let result = store.update(|cfg| {
        cfg.extend(settings.clone());
        cfg.insert("reprocess".into(), json!(options.reprocess));
        cfg.insert("event_sources".into(), json!(sources));
        cfg.insert(
            "map_url".into(),
            json!(map_urls.first().cloned().unwrap_or_default()),
        );
        cfg.insert("map_urls".into(), json!(map_urls));
        cfg.insert("catalog_additional_prompt".into(), json!(prompt));
        for draft in &roles {
            draft.apply(cfg)?;
        }
        Ok(())
    });
    if let Err(e) = result {
        app.state.set_error(format!("設定保存エラー: {e}"));
        return;
    }
    app.state.config_yaml_raw = store.load_raw().ok().flatten().unwrap_or_default();
    if let Some(loaded) = app.state.current_event.as_mut() {
        let event = loaded.document.event_mut();
        let mut saved = event
            .get("crawl_settings")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        saved.extend(settings);
        event.set("crawl_settings", saved);
        app.state.dirty = true;
        if !app.flush_autosave(cx) {
            return;
        }
    }
    if let Some(config) = app.state.config_value() {
        for i in 0..ROLES.len() {
            app.state.settings.reload_role(i, &config);
            app.sync_role_inputs(i, cx);
        }
    }
    app.state.set_info("設定を保存しました");
}
fn load_options(app: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) {
    let Some(config) = app.state.config_value() else {
        app.state.set_error("設定ファイルが見つかりません");
        return;
    };
    app.crawl_ui = Default::default();
    app.reset_crawl_form(cx);
    app.state.crawl_options = CrawlOptions::resolve(Some(&config), None);
    for (key, input) in [
        ("days_before", &app.crawl_days_before_input),
        ("days_after", &app.crawl_days_after_input),
    ] {
        if let Some(v) = config.get(key).and_then(|v| v.as_u64()) {
            input.update(cx, |i, cx| i.set_text(v.to_string(), cx));
        }
    }
    for i in 0..ROLES.len() {
        app.state.settings.reload_role(i, &config);
        app.sync_role_inputs(i, cx);
    }
    app.state.refresh_cookie_status();
    app.run_catalog_fetch(cx);
    app.state.set_info("クロール設定を読み込みました");
}

pub(crate) fn dismiss(app: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> bool {
    if app.state.active_tab != ActiveTab::Queue {
        return false;
    }
    let ui = &mut app.crawl_ui;

    if ui.presets
        || ui.details.is_some()
        || ui.edit_event.is_some()
        || ui.new_source.is_some()
        || ui.prompt_draft.is_some()
    {
        close_dialog(ui);
        cx.notify();
        return true;
    }
    if !ui.tools {
        return false;
    }
    app.crawl_ui.tools = false;

    app.crawl_ui.presets = false;

    cx.notify();
    true
}

const HELP_CRAWL_OVERVIEW: &str = "イベントサイトからサークル情報・おしながき・マップを収集し、解析します。「実行開始」または Ctrl+Enter で巡回・解析をすぐ開始します。実行欄を右クリックすると下見・再処理・実行履歴を開けます。並列数はホイールで変更できます。";
const HELP_CRAWL_SOURCES: &str = "各ソースの欄を直接編集できます。有効な入力は自動保存されます。マップURLは改行または空白・カンマで複数指定できます。共通プロンプトはすべてのソースに適用します。";
const HELP_CRAWL_COOKIE: &str = "プロジェクトの cookies/ フォルダに Netscape 形式の .txt（最大2MB）を置くと、X 収集時に自動検出します。詳細は「設定」タブで確認できます。";
const HELP_CRAWL_OUTPUT: &str =
    "データは選択イベントのフォルダに保存します。保存先は左のイベント選択に連動します。";
const HELP_CRAWL_MODELS: &str = "処理ごとに使用する主モデルとフォールバックの現在設定です。プロバイダー・モデル・推論 effort の変更は「設定」タブで行えます。";
const HELP_CRAWL_REPROCESS: &str = "選択中サークルの X 投稿URL またはローカル画像から、おしながき情報を個別に再解析してキューへ登録します。";

use super::help_trigger;

fn step_heading(
    compact: bool,
    step: &'static str,
    title: &'static str,
    help: Option<(&'static str, &'static str)>,
    cx: &mut Context<EventAutoPinApp>,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(css_px(9.))
        .when(help.is_some(), |d| d.flex_1().min_w_0().mr_2())
        .min_h(css_px(24.))
        .child(
            div()
                .size(css_px(23.))
                .flex_none()
                .rounded_full()
                .border_2()
                .border_color(rgb(0xc6c2f2))
                .text_size(css_px(16.))
                .font_weight(gpui::FontWeight::BOLD)
                .flex()
                .items_center()
                .justify_center()
                .child(step),
        )
        .child(
            div()
                .text_size(css_px(if compact { 16. } else { 18. }))
                .line_height(css_px(if compact { 20. } else { 22.5 }))
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(rgb(TEXT_PRIMARY))
                .child(title),
        )
        .when_some(help, |el, (id, text)| el.child(help_trigger(id, text, cx)))
}

fn toggle_button(
    cx: &mut Context<EventAutoPinApp>,
    id: &'static str,
    label: &str,
    on: bool,
    flip: fn(&mut CrawlOptions),
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(css_px(10.))
        .min_h(css_px(32.))
        .cursor_pointer()
        .text_xs()
        .when_some(
            match id {
                "opt-collect-catalogs" | "opt-skip-images" => Some(Icon::Photo),
                "opt-verbose" => Some(Icon::Document),
                _ => None,
            },
            |d, glyph| d.child(icon(glyph, 21.)),
        )
        .when(id == "opt-twitter", |d| {
            d.child(
                div()
                    .flex_none()
                    .w(css_px(21.))
                    .text_size(css_px(25.))
                    .line_height(css_px(25.))
                    .child("𝕏"),
            )
        })
        .when(id == "opt-twitter", |d| d.gap(css_px(8.)))
        .when(!label.is_empty(), |d| {
            d.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_height(css_px(16.))
                    .child(label.to_owned()),
            )
        })
        .child(
            div()
                .flex_none()
                .w(css_px(42.))
                .h(css_px(24.))
                .rounded_full()
                .border_1()
                .border_color(rgb(if on { 0xad8bf5 } else { 0x7d8794 }))
                .bg(rgb(0x616b75))
                .when(on, |d| d.bg(gradient(180., 0xa875ff, 0x642aff)))
                .p(css_px(2.))
                .child(
                    div()
                        .ml(css_px(if on { 17. } else { 0. }))
                        .size(css_px(18.))
                        .rounded_full()
                        .bg(gradient(180., 0xffffff, 0xe6e7ee)),
                ),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            flip(&mut this.state.crawl_options);
            cx.notify();
        }))
}

fn field_label(text: &'static str) -> Div {
    div()
        .flex_none()
        .text_xs()
        .text_color(rgb(TEXT_SECONDARY))
        .child(text)
}

fn parse_days_input(raw: &str, default: u32) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(default);
    }
    let digits = trimmed.strip_prefix('+').unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|days| *days <= MAX_DAYS)
}

/// 開催日と前後日数から、旧 UI と同じ検索対象期間表示（`YYYY-MM-DD 〜 YYYY-MM-DD`）を組み立てる。
fn compute_date_range_display(form: &CrawlForm) -> (String, u32) {
    let Some(before) = parse_days_input(&form.days_before, DEFAULT_DAYS_BEFORE) else {
        return (
            "検索対象期間: 前後日数を 0〜3650 の整数で指定してください".into(),
            DANGER,
        );
    };
    let Some(after) = parse_days_input(&form.days_after, DEFAULT_DAYS_AFTER) else {
        return (
            "検索対象期間: 前後日数を 0〜3650 の整数で指定してください".into(),
            DANGER,
        );
    };
    if form.event_date.trim().is_empty() {
        return (
            "検索対象期間: イベントを選択（または開催日を入力）してください".into(),
            TEXT_MUTED,
        );
    }
    let Some(base) = parse_event_date(&form.event_date) else {
        return (
            "検索対象期間: 開催日（YYYY-MM-DD）を確認してください".into(),
            DANGER,
        );
    };
    let from = base - Duration::days(i64::from(before));
    let to = base + Duration::days(i64::from(after));
    let today_utc = Utc::now().date_naive();
    let future_only =
        from > today_utc && form.options.collect_catalogs && form.options.enable_twitter_catalog;
    if future_only {
        (
            format!(
                "検索対象期間: {} 〜 {}（両端を含む・UTC）※開始日が未来のため X 検索結果が空になる可能性があります",
                from.format("%Y-%m-%d"),
                to.format("%Y-%m-%d"),
            ),
            WARNING,
        )
    } else {
        (
            format!(
                "検索対象期間: {} 〜 {}（両端を含む・UTC）",
                from.format("%Y-%m-%d"),
                to.format("%Y-%m-%d"),
            ),
            TEXT_SECONDARY,
        )
    }
}

fn open_folder_in_os(dir: &str) -> Result<(), String> {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return Err("出力先フォルダが指定されていません".into());
    }
    let path = Path::new(trimmed);
    if !path.exists() {
        return Err(format!("出力先フォルダが存在しません: {trimmed}"));
    }
    #[cfg(target_os = "windows")]
    let spawn_result = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let spawn_result = std::process::Command::new("open").arg(path).spawn();
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let spawn_result = std::process::Command::new("xdg-open").arg(path).spawn();

    spawn_result
        .map(|_| ())
        .map_err(|e| format!("フォルダを開けません: {e}"))
}

fn preview_panel(
    preview: Option<eap_pipeline::site_preview::SitePreview>,
    feedback_input: gpui::Entity<crate::text_input::TextInput>,
    cx: &mut Context<EventAutoPinApp>,
) -> Div {
    const SHOWN: usize = 10;
    let Some(preview) = preview else {
        return div();
    };
    let rows = preview.rows();
    let total = rows.len();
    div()
        .p_2()
        .rounded_md()
        .bg(rgb(BG_ELEVATED))
        .border_1()
        .border_color(rgb(BORDER_SUBTLE))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(badge(format!("下見抽出: {total} 件"), rgb(SUCCESS)))
                .child(badge(
                    if preview.adapter.is_empty() {
                        "アダプター不明".to_string()
                    } else {
                        preview.adapter.clone()
                    },
                    rgb(ACCENT),
                ))
                .when(preview.rounds > 0, |d| {
                    d.child(badge(format!("修正 {} 回", preview.rounds), rgb(WARNING)))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child(preview.source_url.clone()),
                ),
        )
        .child(
            div()
                .id("preview-rows")
                .max_h(css_px(120.0))
                .overflow_y_scroll()
                .p_2()
                .rounded_sm()
                .bg(rgb(BG_BASE))
                .flex()
                .flex_col()
                .gap(css_px(2.0))
                .children(rows.into_iter().take(SHOWN).map(|row| {
                    div()
                        .flex()
                        .gap_2()
                        .text_xs()
                        .text_color(rgb(TEXT_PRIMARY))
                        .child(
                            div()
                                .w(css_px(64.0))
                                .flex_none()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(row.space),
                        )
                        .child(div().flex_1().min_w_0().child(row.name))
                        .child(
                            div()
                                .w(css_px(110.0))
                                .flex_none()
                                .text_color(rgb(TEXT_MUTED))
                                .child(row.penname),
                        )
                }))
                .when(total > SHOWN, |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(format!("ほか {} 件", total - SHOWN)),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(feedback_input))
                .child(
                    command("btn-q-reparse", "修正指示で再解析").on_click(cx.listener(
                        |this, _, _, cx| {
                            let feedback = this.preview_feedback_input.read(cx).text().to_string();
                            let job = this.state.enqueue_reparse(&feedback);
                            this.after_enqueue("修正指示つきの再解析", job, cx);
                        },
                    )),
                ),
        )
}

const PRESETS: &str = "crawl_model_presets";
fn apply_preset(
    this: &mut EventAutoPinApp,
    name: &str,
    model: &serde_json::Value,
    cx: &mut Context<EventAutoPinApp>,
) {
    for (idx, role) in ROLES.into_iter().enumerate() {
        if let Some(draft) = this.state.settings.roles.get_mut(idx) {
            *draft = eap_core::llm_settings::RoleDraft::load(model, role);
            this.sync_role_inputs(idx, cx);
        }
    }
    this.crawl_ui.preset_selected = name.to_owned();
    close_dialog(&mut this.crawl_ui);
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Grok,
    Preset,
    Model(usize, Which),
    Proxy(usize, Which),
    Detail(usize, Which, Field),
}
fn select_field(
    app: &EventAutoPinApp,
    key: Choice,
    field: Stateful<Div>,
    cx: &mut Context<EventAutoPinApp>,
) -> Stateful<Div> {
    let current = match key {
        Choice::Grok => &app.state.crawl_options.grok_search_mode,
        Choice::Preset => &app.crawl_ui.preset_selected,
        Choice::Model(i, w) | Choice::Proxy(i, w) => &app.state.settings.roles[i].slot(w).model,
        Choice::Detail(i, w, Field::Provider) => &app.state.settings.roles[i].slot(w).provider,
        Choice::Detail(i, w, Field::Effort) => &app.state.settings.roles[i].slot(w).effort,
    };
    let mut options: Vec<(String, String)> = Vec::new();
    let mut presets = serde_json::Map::new();
    match key {
        Choice::Grok => options.extend(
            [("api", "API"), ("build", "Grok Build"), ("bot", "Grok Bot")]
                .map(|(v, label)| (v.into(), label.into())),
        ),
        Choice::Preset => {
            presets = app
                .state
                .config_value()
                .and_then(|v| v.get(PRESETS)?.as_object().cloned())
                .unwrap_or_default();
            options.push((String::new(), "標準設定".into()));
            options.extend(presets.keys().map(|v| (v.clone(), v.clone())));
        }
        Choice::Model(idx, which) | Choice::Proxy(idx, which) => {
            let slot = app.state.settings.roles[idx].slot(which);
            if slot.provider == "cli:codex"
                && let Some(cache) = &app.crawl_ui.codex_models
            {
                options.clone_from(cache);
            }
            options.extend(
                app.state
                    .catalog_models(&slot.provider)
                    .into_iter()
                    .map(|item| (item.id, item.label)),
            );
            for model in model_suggestions(&slot.provider)
                .iter()
                .copied()
                .chain(std::iter::once(slot.model.as_str()))
            {
                if !model.is_empty() && !options.iter().any(|(id, _)| id == model) {
                    if slot.provider == "cli:codex"
                        && app.crawl_ui.codex_models.is_some()
                        && model != slot.model
                    {
                        continue;
                    }
                    options.push((
                        model.into(),
                        suggested_model_label(app, &slot.provider, model),
                    ));
                }
            }
        }
        Choice::Detail(_, _, Field::Provider) => {
            options.extend(PROVIDERS.iter().map(|p| (p.value.into(), p.label.into())))
        }
        Choice::Detail(idx, which, Field::Effort) => options.extend(
            app.state.settings.roles[idx]
                .slot(which)
                .efforts()
                .into_iter()
                .map(|e| (e.into(), e.into())),
        ),
    }
    let selected = options
        .iter()
        .position(|(value, _)| value == current)
        .unwrap_or(0);
    let (values, labels): (Vec<_>, Vec<_>) = options.into_iter().unzip();
    super::select::field(field, labels, selected, cx, move |this, index, cx| {
        let value = values[index].clone();
        let model = presets.get(&value);
        match key {
            Choice::Grok => this.state.crawl_options.grok_search_mode.clone_from(&value),
            Choice::Preset => {
                if let Some(data) = model {
                    apply_preset(this, &value, data, cx)
                } else {
                    this.crawl_ui.preset_selected.clear()
                }
            }
            Choice::Model(idx, which) | Choice::Proxy(idx, which) => {
                this.choose_role_model(idx, which, &value, cx);
                if which == Which::Fallback
                    && let Some(draft) = this.state.settings.roles.get_mut(idx)
                {
                    draft.set_fallback_enabled(true);
                }
            }
            Choice::Detail(idx, which, Field::Provider) => {
                this.choose_role_provider(idx, which, &value, cx)
            }
            Choice::Detail(idx, which, Field::Effort) => {
                this.choose_role_effort(idx, which, &value, cx)
            }
        }
        cx.notify();
    })
}
fn preset_editor(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let presets = app
        .state
        .config_value()
        .and_then(|v| v.get(PRESETS).and_then(|v| v.as_object()).cloned())
        .unwrap_or_default();
    div()
        .flex()
        .flex_col()
        .gap(css_px(10.))
        .children(
            presets
                .into_iter()
                .enumerate()
                .map(|(index, (name, model))| {
                    let label = name.clone();
                    let remove = name.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .p(css_px(10.))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .rounded(css_px(7.))
                        .child(div().flex_1().child(label))
                        .child(
                            div()
                                .id(("load-preset", index))
                                .cursor_pointer()
                                .text_color(rgb(ACCENT))
                                .child("読み込む")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    apply_preset(this, &name, &model, cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id(("delete-preset", index))
                                .cursor_pointer()
                                .text_color(rgb(DANGER))
                                .child("削除")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Err(e) = ConfigStore::new(this.state.root.config_yaml())
                                        .update(|cfg| {
                                            if let Some(presets) =
                                                cfg.get_mut(PRESETS).and_then(|v| v.as_object_mut())
                                            {
                                                presets.remove(&remove);
                                            }
                                            Ok(())
                                        })
                                    {
                                        this.state.set_error(e.to_string());
                                    } else if this.crawl_ui.preset_selected == remove {
                                        this.crawl_ui.preset_selected.clear();
                                    }
                                    cx.notify();
                                })),
                        )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child("プリセット名")
                .child(div().flex_1().children(app.crawl_ui.preset_name.clone()))
                .child(
                    action("save-preset", "現在の設定を保存").on_click(cx.listener(
                        |this, _, _, cx| {
                            let Some(input) = &this.crawl_ui.preset_name else {
                                return;
                            };
                            let name: String = input
                                .read(cx)
                                .text()
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                                .chars()
                                .take(80)
                                .collect();
                            if name.is_empty() {
                                this.crawl_ui.dialog_error =
                                    Some("プリセット名を入力してください".into());
                                cx.notify();
                                return;
                            }
                            let result =
                                ConfigStore::new(this.state.root.config_yaml()).update(|cfg| {
                                    let mut model = serde_json::Map::new();
                                    for draft in &this.state.settings.roles {
                                        draft.apply(&mut model)?;
                                    }
                                    let presets = cfg
                                        .entry(PRESETS)
                                        .or_insert_with(|| json!({}))
                                        .as_object_mut()
                                        .ok_or("プリセットを読み込めません")?;
                                    presets.insert(name.clone(), model.into());
                                    Ok(())
                                });
                            match result {
                                Ok(()) => {
                                    this.crawl_ui.preset_selected = name;
                                    this.crawl_ui.presets = false;
                                }
                                Err(e) => this.state.set_error(e.to_string()),
                            }
                            cx.notify();
                        },
                    )),
                ),
        )
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Provider,
    Effort,
}
fn close_dialog(ui: &mut CrawlUi) {
    ui.presets = false;

    ui.details = None;
    ui.edit_event = None;
    ui.new_source = None;
    ui.prompt_draft = None;
    ui.dialog_error = None;
    ui.dialog_scroll = Default::default();
}
fn save_dialog(
    this: &mut EventAutoPinApp,
    cx: &mut Context<EventAutoPinApp>,
) -> Result<(), String> {
    if let Some(fields) = &this.crawl_ui.edit_event {
        let [name, date, venue] = fields
            .each_ref()
            .map(|f| f.read(cx).text().trim().to_owned());
        let idx = this
            .state
            .selected_event_index
            .ok_or("イベントを選択してください")?;
        this.state
            .update_event_inline(idx, &name, &date, &venue)
            .map_err(|e| e.to_string())?;
        this.sync_event_meta_inputs(cx);
        this.crawl_date_input
            .update(cx, |i, cx| i.set_text(date, cx));
        this.schedule_autosave(cx);
    } else if let Some(fields) = &this.crawl_ui.new_source {
        let [name, url, maps, extra] = fields
            .each_ref()
            .map(|f| f.read(cx).text().trim().to_owned());
        if url.is_empty() {
            return Err("URLを入力してください".into());
        }
        let (map_urls, bad) = parse_urls(&maps);
        if !bad.is_empty() {
            return Err("マップURLを確認してください".into());
        }
        let source = EventSource {
            url: url.clone(),
            name,
            map_urls,
            catalog_additional_prompt: extra,
        };
        let rows = &mut this.crawl_ui.rows;
        let blank = (rows.len() == 1
            && rows[0]
                .fields
                .iter()
                .all(|f| f.read(cx).text().trim().is_empty()))
        .then(|| rows.remove(0));
        rows.push(SourceRow::new(url, Some(&source), cx));
        if let Some(error) = this.crawl_ui.source_error(cx) {
            this.crawl_ui.rows.pop();
            this.crawl_ui.rows.extend(blank);
            return Err(error);
        }
        persist_sources(this, cx);
    } else if let Some(input) = this.crawl_ui.prompt_draft.take() {
        this.crawl_ui.prompt = Some(input);
    }
    Ok(())
}
fn model_details(
    app: &EventAutoPinApp,
    only: Option<usize>,
    cx: &mut Context<EventAutoPinApp>,
) -> Div {
    let mut body = div().flex().flex_col().gap(css_px(12.));
    for (idx, title) in [
        (0, "テキスト解析"),
        (1, "サイト構造解析"),
        (3, "おしながき解析"),
        (2, "画像処理"),
    ] {
        if only.is_some_and(|i| i != idx) {
            continue;
        }
        let Some(draft) = app.state.settings.roles.get(idx) else {
            continue;
        };
        let mut section = div()
            .flex()
            .flex_col()
            .gap(css_px(12.))
            .py(css_px(16.))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_size(css_px(15.))
                    .mb(css_px(2.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(title),
            );
        for which in [Which::Primary, Which::Fallback] {
            let fallback = which == Which::Fallback;
            if fallback {
                section = section.child(
                    div()
                        .flex()
                        .gap(css_px(12.))
                        .child(div().w(css_px(140.)).child("フォールバック"))
                        .child(
                            div()
                                .id(("use-backup", idx))
                                .cursor_pointer()
                                .child(if draft.fallback_enabled {
                                    "☑  予備を使う"
                                } else {
                                    "☐  予備を使う"
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(draft) = this.state.settings.roles.get_mut(idx) {
                                        draft.set_fallback_enabled(!draft.fallback_enabled);
                                    }

                                    cx.notify();
                                })),
                        ),
                );
            }
            let slot = draft.slot(which);
            for field in [Field::Provider, Field::Effort] {
                let key = Choice::Detail(idx, which, field);
                let id = idx * 4 + which as usize * 2 + field as usize;
                let (label, value, choices): (&str, &String, Vec<(String, String)>) = match field {
                    Field::Provider => (
                        if fallback {
                            "予備プロバイダー"
                        } else {
                            "主プロバイダー"
                        },
                        &slot.provider,
                        PROVIDERS
                            .iter()
                            .map(|p| (p.value.into(), p.label.into()))
                            .collect(),
                    ),
                    Field::Effort => (
                        if fallback {
                            "予備effort"
                        } else {
                            "主effort"
                        },
                        &slot.effort,
                        slot.efforts()
                            .into_iter()
                            .map(|e| (e.into(), e.into()))
                            .collect(),
                    ),
                };
                let selected = choices
                    .iter()
                    .find(|(v, _)| v == value)
                    .map(|(_, s)| s)
                    .unwrap_or(value);
                let enabled = (!fallback || draft.fallback_enabled) && !choices.is_empty();
                let field = div()
                    .id(("detail-field", id))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .rounded(css_px(5.))
                    .bg(rgb(INNER))
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(selected.to_owned())
                    .child(super::select::arrow());
                let select = div().flex_1().child(if enabled {
                    select_field(app, key, field.cursor_pointer(), cx)
                } else {
                    field.opacity(0.55)
                });
                section = section.child(
                    div()
                        .flex()
                        .gap(css_px(12.))
                        .child(div().w(css_px(140.)).child(label.to_owned()))
                        .child(select),
                );
                if matches!(key, Choice::Detail(_, _, Field::Provider)) {
                    let model = div()
                        .id(("model-proxy", id))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .rounded(css_px(5.))
                        .bg(rgb(INNER))
                        .px_2()
                        .py_1()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(slot.model.clone())
                        .child(super::select::arrow());
                    section = section.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(css_px(12.))
                            .child(div().w(css_px(140.)).child(if fallback {
                                "予備モデル"
                            } else {
                                "主モデル"
                            }))
                            .child(div().flex_1().child(if enabled {
                                select_field(
                                    app,
                                    Choice::Proxy(idx, which),
                                    model.cursor_pointer(),
                                    cx,
                                )
                            } else {
                                model.opacity(0.55)
                            })),
                    );
                }
            }
        }
        let order = if draft.fallback_enabled {
            format!("{} → {}", draft.primary.model, draft.fallback.model)
        } else {
            draft.primary.model.clone()
        };
        body = body.child(section.child(div().text_color(rgb(TEXT_SECONDARY)).child(order)));
    }
    body.child(
        action("refresh-models", "モデル候補を再取得")
            .on_click(cx.listener(|this, _, _, cx| this.run_catalog_fetch(cx))),
    )
}
fn dialog(
    app: &EventAutoPinApp,
    window: &Window,
    cx: &mut Context<EventAutoPinApp>,
) -> Option<gpui::AnyElement> {
    let ui = &app.crawl_ui;
    let fields = |labels: &[&str], inputs: &[Entity<TextInput>]| {
        div()
            .flex()
            .flex_col()
            .gap(css_px(12.))
            .children(labels.iter().zip(inputs).map(|(label, input)| {
                div()
                    .flex()
                    .gap(css_px(12.))
                    .items_center()
                    .child(div().w(css_px(140.)).child((*label).to_owned()))
                    .child(div().flex_1().child(input.clone()))
            }))
    };
    let (title, body) = if ui.presets {
        ("プリセット管理", preset_editor(app, cx))
    } else if let Some(only) = ui.details {
        ("AIモデル詳細設定", model_details(app, only, cx))
    } else if let Some(inputs) = &ui.edit_event {
        (
            "イベント情報を編集",
            fields(&["イベント名", "開催日", "会場"], inputs),
        )
    } else if let Some(inputs) = &ui.new_source {
        (
            "収集ソースを追加",
            fields(&["ソース名", "URL", "マップURL", "追加プロンプト"], inputs),
        )
    } else if let Some(input) = &ui.prompt_draft {
        (
            "共通プロンプト",
            div()
                .flex()
                .flex_col()
                .gap(css_px(12.))
                .child("すべてのソースに適用する指示")
                .child(input.clone()),
        )
    } else {
        return None;
    };
    let modal =
        div()
            .id("crawl-dialog")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .bg(rgb(PANEL))
            .w(css_px(680.))
            .max_w(window.viewport_size().width - px(40.))
            .max_h(window.viewport_size().height - px(60.))
            .border_1()
            .border_color(rgb(BORDER))
            .rounded(css_px(13.))
            .p(css_px(22.))
            .overflow_y_scroll()
            .track_scroll(&ui.dialog_scroll)
            .flex()
            .flex_col()
            .gap(css_px(22.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(css_px(20.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(title)
                    .child(
                        div()
                            .id("close-dialog")
                            .cursor_pointer()
                            .child("×")
                            .on_click(cx.listener(|this, _, _, cx| {
                                close_dialog(&mut this.crawl_ui);
                                cx.notify();
                            })),
                    ),
            )
            .child(body.flex_none())
            .when_some(ui.dialog_error.clone(), |d, error| {
                d.child(div().text_color(rgb(DANGER)).child(error))
            })
            .when(!ui.presets && ui.details.is_none(), |d| {
                d.child(div().flex().justify_end().child(
                    action("save-crawl-dialog", "保存").on_click(cx.listener(|this, _, _, cx| {
                        match save_dialog(this, cx) {
                            Ok(()) => close_dialog(&mut this.crawl_ui),
                            Err(error) => this.crawl_ui.dialog_error = Some(error),
                        }
                        cx.notify();
                    })),
                ))
            });
    Some(
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(gpui::rgba(0x030a16bb))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    close_dialog(&mut this.crawl_ui);
                    cx.notify();
                }),
            )
            .child(modal)
            .child(crate::scrollbar::render(ui.dialog_scroll.clone(), cx))
            .into_any_element(),
    )
}
// 旧codex_candidate_modelsと同じ表示用キャッシュだけを参照する。
// 保存したモデルが一覧から消えても、別候補を自動選択しない。
fn codex_models() -> Option<Vec<(String, String)>> {
    let path = Path::new(&std::env::var_os("USERPROFILE")?).join(".codex/models_cache.json");
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let rows: Vec<_> = data
        .get("models")?
        .as_array()?
        .iter()
        .filter_map(|item| {
            let id = item["slug"].as_str()?;
            if id.is_empty() || item["visibility"] != "list" {
                return None;
            }
            let name = item["display_name"].as_str().unwrap_or(id);
            let suffix = match item["input_modalities"].as_array() {
                Some(inputs) if inputs.iter().any(|v| v == "text") => "",
                Some(_) => return None,
                None => " / 能力未確認",
            };
            Some((id.to_owned(), format!("{name} / Codex CLI cache{suffix}")))
        })
        .collect();
    (!rows.is_empty()).then_some(rows)
}

fn suggested_model_label(app: &EventAutoPinApp, provider: &str, model: &str) -> String {
    if matches!(model, "無効" | "—" | "") {
        return model.to_owned();
    }
    if provider == "cli:codex"
        && let Some(cache) = &app.crawl_ui.codex_models
    {
        return cache
            .iter()
            .find(|(id, _)| id == model)
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| format!("{model}（能力未確認）"));
    }
    if provider == "cli:grok"
        && matches!(
            app.state.extras.catalog,
            crate::features::CatalogState::Done(_)
        )
    {
        return if model_suggestions(provider).contains(&model) {
            format!("{model} / Grok Build")
        } else {
            format!("{model}（能力未確認）")
        };
    }

    // カタログにない保存値は削らず、取得できたモデルと区別する。
    if eap_pipeline::model_catalog::catalog_provider(provider).is_some() {
        return format!("{model}（利用状態未確認）");
    }
    if !model_suggestions(provider).contains(&model) {
        return model.to_owned();
    }
    match provider {
        "cli:codex" => {
            let mut words = model.split('-');
            let name = words.next().unwrap_or_default().to_uppercase();
            let version = words.next().unwrap_or_default();
            let variant = words
                .map(|word| {
                    let mut chars = word.chars();
                    chars
                        .next()
                        .map(|first| format!(" {}{}", first.to_uppercase(), chars.as_str()))
                        .unwrap_or_default()
                })
                .collect::<String>();
            format!("{name}-{version}{variant} / CLI候補")
        }
        "cli:grok" | "cli:antigravity" => format!("{model} / CLI候補"),
        "cli:claude" => format!("{model} / 候補"),
        _ => model.to_owned(),
    }
}

fn model_summary_table(
    app: &EventAutoPinApp,
    width: f32,
    cx: &mut Context<EventAutoPinApp>,
) -> Div {
    let title_size = if width <= 1080. {
        14.
    } else if width <= 1400. {
        12.
    } else {
        13.
    };
    // 旧固定レイアウト表は末尾の40pxを除いて34:31:27で分配する。
    let title_weight = if width >= 1600. { 35. } else { 34. };
    let column = |weight: f32| {
        let mut cell = div().flex_1().min_w_0();
        cell.style().flex_grow = Some(weight);
        cell
    };
    let heading = |weight, label: &'static str| column(weight).pl(css_px(8.)).child(label);
    let mut table = div()
        .rounded(css_px(9.))
        .overflow_hidden()
        .border_1()
        .border_color(rgb(BORDER))
        .flex()
        .flex_col()
        .child(
            div()
                .py(css_px(8.))
                .bg(rgb(TOP))
                .flex()
                .items_center()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .line_height(css_px(16.))
                .child(heading(title_weight, "処理"))
                .child(heading(31., "使用モデル（主）"))
                .child(heading(27., "フォールバック"))
                .child(div().w(css_px(40.)).flex_none()),
        );
    for (idx, title) in [
        (0, "テキスト解析"),
        (1, "サイト構造解析"),
        (3, "おしながき解析"),
        (2, "画像処理"),
    ] {
        let Some(draft) = app.state.settings.roles.get(idx) else {
            continue;
        };
        let mut row = div()
            .min_h(css_px(70.))
            .h(css_px(70.))
            .flex_none()
            .border_t_1()
            .border_color(rgb(BORDER))
            .flex()
            .items_center()
            .text_xs()
            .child(
                column(title_weight)
                    .h_full()
                    .bg(rgb(BG_ELEVATED))
                    .px(css_px(6.))
                    .flex()
                    .items_center()
                    .text_size(css_px(title_size))
                    .line_height(css_px(title_size * 1.6))
                    .text_color(rgb(TEXT_SECONDARY))
                    .gap(css_px(if width <= 1400. { 5. } else { 9. }))
                    .child(icon(
                        match idx {
                            1 => Icon::Tree,
                            2 => Icon::Photo,
                            _ => Icon::Document,
                        },
                        if width <= 1400. { 17. } else { 21. },
                    ))
                    .child(title),
            );
        for which in [Which::Primary, Which::Fallback] {
            let slot = draft.slot(which);
            let primary = which == Which::Primary;
            let model = if !primary && !draft.fallback_enabled {
                "無効"
            } else if slot.model.is_empty() {
                "—"
            } else {
                &slot.model
            };
            let effort = if slot.effort.is_empty() {
                "—"
            } else {
                &slot.effort
            };
            row = row.child(
                column(if primary { 31. } else { 27. })
                    .px(css_px(6.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(css_px(5.))
                    .child(select_field(
                        app,
                        Choice::Model(idx, which),
                        div()
                            .id(("select-model", idx * 2 + usize::from(primary)))
                            .w_full()
                            .bg(rgb(INNER))
                            .rounded(css_px(5.))
                            .border_1()
                            .border_color(rgb(BORDER))
                            .py(css_px(3.))
                            .line_height(css_px(12. * 20. / 14.))
                            .pl(css_px(8.))
                            .pr(css_px(5.))
                            .gap(css_px(5.))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(
                                        app.state
                                            .catalog_models(&slot.provider)
                                            .into_iter()
                                            .find(|item| item.id == model)
                                            .map(|item| item.label)
                                            .unwrap_or_else(|| {
                                                suggested_model_label(app, &slot.provider, model)
                                            }),
                                    ),
                            )
                            .child(super::select::arrow().w(css_px(12.))),
                        cx,
                    ))
                    .when(primary, |d| {
                        d.child(
                            div()
                                .px(css_px(10.))
                                .rounded(css_px(8.))
                                .bg(rgb(TOP))
                                .text_size(css_px(11.))
                                .line_height(css_px(11. * 20. / 14.))
                                .text_color(rgb(0xb7c4d5))
                                .child(format!("effort : {effort}")),
                        )
                    }),
            );
        }
        table = table.child(
            row.child(
                div()
                    .id(("settings-gear", idx))
                    .size(css_px(32.))
                    .mx(css_px(4.))
                    .flex_none()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .rounded(css_px(7.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(css_px(19.))
                    .child(icon(Icon::Gear, 21.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.crawl_ui.details = Some(Some(idx));
                        this.crawl_ui.dialog_scroll = Default::default();

                        cx.notify();
                    })),
            ),
        );
    }
    table
}

pub fn render(
    app: &mut EventAutoPinApp,
    window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let width = f32::from(window.viewport_size().width) * 16. / f32::from(window.rem_size());
    let compact = width <= 1400.;
    let stacked = width <= 1080.;
    if app.crawl_ui.rows.is_empty() {
        let initial = app.crawl_form(cx);
        let mut urls = parse_urls(&initial.urls).0;
        if urls.is_empty() && app.state.current_event.is_none() {
            urls.extend(
                initial
                    .known_sources
                    .iter()
                    .map(|s| s.url.clone())
                    .filter(|s| !s.is_empty()),
            );
        }
        for url in urls {
            let saved = initial.known_sources.iter().find(|s| s.url == url);
            let row = SourceRow::new(url, saved, cx);
            if row.fields[0].read(cx).text().trim().is_empty() {
                let number = app.crawl_ui.rows.len() + 1;
                row.fields[0].update(cx, |input, cx| {
                    input.set_text(format!("ソース{number}"), cx)
                });
            }
            app.crawl_ui.rows.push(row);
        }
        if app.crawl_ui.rows.is_empty() {
            let blank = SourceRow::new(String::new(), None, cx);
            app.crawl_url_input = blank.fields[1].clone();
            app.crawl_ui.rows.push(blank);
        }
        app.crawl_ui.preset_name = Some(cx.new(|cx| TextInput::new("新しいプリセット", cx)));
        let prompt = app
            .state
            .config_value()
            .and_then(|v| {
                v.get("catalog_additional_prompt")
                    .and_then(|p| p.as_str())
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        app.crawl_ui.prompt =
            Some(cx.new(|cx| TextInput::new("共通プロンプト", cx).with_value(prompt)));
    }
    let running = app.state.worker_running.load(Ordering::SeqCst);
    let concurrency = app.worker_concurrency;
    let jobs = app.state.queue_jobs.clone();
    let logs = app.state.queue_logs.clone();
    let selected_job = app.state.selected_job_id;
    let history_lines = if app.crawl_ui.tools {
        app.state.reprocess_history_lines(80)
    } else {
        Vec::new()
    };
    let pending_job_ids: Vec<i64> = jobs
        .iter()
        .filter(|j| matches!(j.state.as_str(), "queued" | "retry"))
        .map(|j| j.id)
        .collect();
    let pending_count = pending_job_ids.len();

    let form = app.crawl_form(cx);
    let source_error = app.crawl_ui.source_error(cx);
    let mut check = form.check();
    if let Some(error) = &source_error {
        check.errors.insert(0, error.clone());
    }
    let options = form.options.clone();
    use crate::features::CatalogState;
    use crate::settings_model::ProbeState;
    let loaded = matches!(app.state.extras.catalog, CatalogState::Done(_));
    if app.crawl_ui.catalog_loaded != loaded {
        app.crawl_ui.codex_models = if loaded { codex_models() } else { None };
        app.crawl_ui.catalog_loaded = loaded;
    }
    if !options.reprocess && matches!(app.state.extras.catalog, CatalogState::Idle) {
        app.run_catalog_fetch(cx);
    }
    let grok_active =
        options.use_grok_search && options.collect_catalogs && options.enable_twitter_catalog;
    let mode = &options.grok_search_mode;
    let grok_status = if grok_active {
        Some(match &app.state.settings.probe {
            ProbeState::Done {
                mode: checked,
                probe,
            } if checked == mode => probe.summary_for(mode),
            ProbeState::Failed {
                mode: checked,
                reason,
            } if checked == mode => format!("Grok検索確認失敗: {reason}"),
            _ => {
                if app.state.start_grok_probe_for(mode.clone()) {
                    app.schedule_probe_poll(cx);
                }
                "Grok検索の利用可否を確認中…".to_string()
            }
        })
    } else {
        None
    };

    let (date_range_text, date_range_color) = compute_date_range_display(&form);
    let event_display = app.state.current_event.as_ref().map(|loaded| {
        let name = loaded.document.event_name();
        let date = loaded.document.event_date();
        if name.trim().is_empty() {
            loaded.entry.dir_name.clone()
        } else if date.trim().is_empty() {
            name.to_string()
        } else {
            format!("{name} / {date}")
        }
    });
    if app.state.current_event.is_none() {
        check.errors.push(
            if options.reprocess {
                "再処理には既存イベントの選択が必要です"
            } else {
                "実行対象のイベントを選択してください"
            }
            .into(),
        );
    }
    if let CatalogState::Done(catalog) = &app.state.extras.catalog {
        for (index, label, active) in [
            (0, "テキスト解析", !options.reprocess),
            (1, "サイト構造解析", !options.reprocess),
            (
                3,
                "おしながき解析",
                options.collect_catalogs && (options.enable_twitter_catalog || options.reprocess),
            ),
            (
                2,
                "画像処理",
                options.regenerate_coordinates
                    || (!options.reprocess && !options.skip_circle_images)
                    || options.collect_catalogs,
            ),
        ] {
            if !active {
                continue;
            }
            let Some(role) = app.state.settings.roles.get(index) else {
                continue;
            };
            if role.primary.model.is_empty() {
                check.errors.push(format!("{label}の主モデルが未選択です"));
            } else if let Some(provider) =
                eap_pipeline::model_catalog::catalog_provider(&role.primary.provider)
            {
                if catalog.without_key.iter().any(|p| p == provider) {
                    check.errors.push(format!("{label}のAPI認証が未設定です"));
                } else if catalog
                    .problems
                    .iter()
                    .any(|p| p.provider == provider && p.status == "permission_denied")
                {
                    check
                        .errors
                        .push(format!("{label}のAPI権限を確認できません"));
                }
            }
        }
    }
    let run_ready = check.is_ok();
    let preview = app.state.extras.preview.clone();
    let cookie_summary = match &app.state.settings.cookie {
        Some(Ok(report)) => (
            format!("{}/{}", report.valid, report.total),
            if report.total > 0 && report.valid == report.total {
                0x80db9b
            } else {
                0xf7bd76
            },
        ),
        Some(Err(_)) => ("確認失敗".into(), 0xf7bd76),
        None => ("確認中…".into(), 0xb7c4d5),
    };

    // Step 1: 収集対象（イベントソース）
    let source_table = div()
        .rounded(css_px(9.))
        .border_1()
        .border_color(rgb(BORDER))
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .bg(rgb(TOP))
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .py(css_px(8.))
                .line_height(css_px(16.))
                .child(div().w(css_px(30.)).flex_none().pl(css_px(8.)).child("#"))
                .children(
                    ["ソース名", "URL", "マップURL", "追加プロンプト"]
                        .into_iter()
                        .zip([0.16, 0.34, 0.29, 0.])
                        .map(|(label, w)| {
                            div()
                                .when(w > 0., |d| d.w(relative(w)).flex_none())
                                .when(w == 0., |d| d.flex_1())
                                .pl(css_px(8.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(label)
                        }),
                )
                .child(div().w(css_px(38.)).flex_none()),
        )
        .children(app.crawl_ui.rows.iter().enumerate().map(|(index, row)| {
            div()
                .flex()
                .items_start()
                .py(css_px(5.))
                .border_t_1()
                .border_color(rgb(BORDER))
                .text_xs()
                .child(
                    div()
                        .w(css_px(30.))
                        .flex_none()
                        .pl(css_px(7.))
                        .child((index + 1).to_string()),
                )
                .children(
                    row.fields
                        .iter()
                        .zip([0.16, 0.34, 0.29, 0.])
                        .map(|(field, w)| {
                            div()
                                .when(w > 0., |d| d.w(relative(w)).flex_none())
                                .when(w == 0., |d| d.flex_1())
                                .min_w_0()
                                .px(css_px(4.))
                                .child(field.clone())
                        }),
                )
                .child(
                    div()
                        .id(("remove-source", index))
                        .flex_none()
                        .mx(css_px(5.))
                        .size(css_px(28.))
                        .rounded(css_px(7.))
                        .bg(gradient(180., TOP, INNER))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .justify_center()
                        .items_center()
                        .cursor_pointer()
                        .hover(|d| d.text_color(rgb(DANGER)))
                        .child(icon(Icon::Trash, 18.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.crawl_ui.rows.remove(index);
                            if this.crawl_ui.rows.is_empty() {
                                this.crawl_ui
                                    .rows
                                    .push(SourceRow::new(String::new(), None, cx));
                            }
                            persist_sources(this, cx);
                            cx.notify();
                        })),
                )
        }));
    let step1_panel = card()
        .pt(css_px(8.))
        .pb(css_px(9.))
        .gap(css_px(7.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .min_h(css_px(28.))
                .flex_wrap()
                .child(step_heading(
                    compact,
                    "1",
                    "収集対象（イベントソース）",
                    Some(("help-crawl-sources", HELP_CRAWL_SOURCES)),
                    cx,
                ))
                .child(
                    action("add-source", "＋ ソースを追加")
                        .px(css_px(10.))
                        .py(css_px(4.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(error) = this.crawl_ui.source_error(cx) {
                                this.state.set_error(error);
                            } else {
                                this.crawl_ui.new_source = Some(
                                    ["ソース名", "https://", "https://", "追加プロンプト"]
                                        .map(|label| cx.new(|cx| TextInput::new(label, cx))),
                                );
                            }
                            cx.notify();
                        })),
                ),
        )
        .child(source_table)
        .when_some(source_error, |d, error| {
            d.child(div().text_xs().text_color(rgb(0xffa3a8)).child(error))
        })
        .child(
            div().flex().justify_end().child(
                action("common-prompt", "共通プロンプト")
                    .text_size(css_px(11.))
                    .line_height(css_px(15.4))
                    .px(css_px(7.))
                    .py(css_px(3.))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let current = this
                            .crawl_ui
                            .prompt
                            .as_ref()
                            .map_or("", |p| p.read(cx).text())
                            .to_owned();
                        this.crawl_ui.prompt_draft =
                            Some(cx.new(|cx| TextInput::new("", cx).with_value(current)));
                        cx.notify();
                    })),
            ),
        )
        .when(preview.is_some(), |el| {
            el.child(preview_panel(
                preview,
                app.preview_feedback_input.clone(),
                cx,
            ))
        });

    // Step 2: 収集オプション（期間計算表示含む）
    let step2_panel = card()
        .pt(css_px(8.))
        .pb(css_px(9.))
        .flex()
        .flex_col()
        .gap(css_px(5.))
        .child(step_heading(compact, "2", "収集オプション", None, cx))
        .child(
            div()
                .flex()
                .when(compact && !stacked || width <= 700., |d| d.flex_col())
                .gap(css_px(if compact { 9. } else { 14. }))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .when(!compact || stacked, |d| d.flex_col())
                        .gap(css_px(12.))
                        .p(css_px(9.))
                        .rounded(css_px(9.))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .child(
                            toggle_button(
                                cx,
                                "opt-collect-catalogs",
                                "おしながき（本文＋画像）を取得",
                                options.collect_catalogs,
                                |o| o.collect_catalogs = !o.collect_catalogs,
                            )
                            .when(compact && !stacked, |d| d.flex_1().min_w_0()),
                        )
                        .child(
                            toggle_button(
                                cx,
                                "opt-skip-images",
                                "サークル画像を取得",
                                !options.skip_circle_images,
                                |o| o.skip_circle_images = !o.skip_circle_images,
                            )
                            .when(compact && !stacked, |d| d.flex_1().min_w_0()),
                        ),
                )
                .child(
                    div()
                        .when(!compact || stacked, |d| d.w(relative(0.6)))
                        .px(css_px(9.))
                        .py(css_px(5.))
                        .rounded(css_px(9.))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .flex_col()
                        .gap(css_px(2.))
                        .child(
                            toggle_button(
                                cx,
                                "opt-twitter",
                                "Twitter / X 収集設定",
                                options.enable_twitter_catalog,
                                |o| o.enable_twitter_catalog = !o.enable_twitter_catalog,
                            )
                            .min_h(css_px(27.))
                            .text_sm()
                            .font_weight(gpui::FontWeight::BOLD),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(css_px(6.))
                                .child(
                                    div()
                                        .flex_1()
                                        .text_size(css_px(11.))
                                        .flex()
                                        .items_center()
                                        .gap(css_px(6.))
                                        .child(icon(Icon::Calendar, 21.))
                                        .child("検索期間（開催日の前後）"),
                                )
                                .child(div().text_size(css_px(11.)).child("前"))
                                .child(
                                    div()
                                        .w(css_px(53.0))
                                        .child(app.crawl_days_before_input.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child("〜  後"),
                                )
                                .child(
                                    div()
                                        .w(css_px(53.0))
                                        .child(app.crawl_days_after_input.clone()),
                                ),
                        )
                        .child(
                            div()
                                .id("crawl-date-range")
                                .ml(css_px(28.))
                                .bg(gpui::rgba(0x7962e726))
                                .rounded(css_px(6.))
                                .px(css_px(8.))
                                .py(css_px(1.))
                                .line_height(css_px(16.))
                                .text_size(css_px(11.))
                                .text_color(rgb(date_range_color))
                                .child(date_range_text),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(icon(Icon::Search, 21.))
                                .child(div().flex_1().text_xs().child("Grok検索を使用"))
                                .child(select_field(
                                    app,
                                    Choice::Grok,
                                    div()
                                        .id("opt-grok-mode")
                                        .w(relative(0.39))
                                        .h(css_px(27.))
                                        .bg(rgb(INNER))
                                        .border_1()
                                        .border_color(rgb(BORDER))
                                        .rounded(css_px(5.))
                                        .cursor_pointer()
                                        .px(css_px(7.))
                                        .py(css_px(2.))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(match options.grok_search_mode.as_str() {
                                            "build" => "Grok Build",
                                            "bot" => "Grok Bot",
                                            _ => "API",
                                        })
                                        .child(super::select::arrow())
                                        .text_xs()
                                        .line_height(css_px(20.)),
                                    cx,
                                ))
                                .child(toggle_button(
                                    cx,
                                    "opt-grok",
                                    "",
                                    options.use_grok_search,
                                    |o| o.use_grok_search = !o.use_grok_search,
                                )),
                        )
                        .when_some(grok_status, |d, status| {
                            d.child(
                                div()
                                    .text_size(css_px(11.))
                                    .line_height(css_px(16.))
                                    .text_color(rgb(0xb7c4d5))
                                    .child(status),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .gap(css_px(7.))
                                .mt(css_px(5.))
                                .items_center()
                                .text_xs()
                                .child("Cookieファイル")
                                .child(
                                    div()
                                        .flex_1()
                                        .text_right()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(cookie_summary.1))
                                        .child(cookie_summary.0),
                                )
                                .child(
                                    div()
                                        .id("refresh-cookie")
                                        .size(css_px(28.))
                                        .border_1()
                                        .border_color(rgb(BORDER))
                                        .rounded(css_px(7.))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(icon(Icon::Refresh, 21.))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.state.refresh_cookie_status();
                                            cx.notify();
                                        })),
                                )
                                .child(help_trigger("help-crawl-cookie", HELP_CRAWL_COOKIE, cx)),
                        ),
                ),
        );

    // Step 3: その他の設定＋出力先
    let step3_panel = card()
        .flex()
        .flex_col()
        .gap_2()
        .child(step_heading(compact, "3", "その他の設定", None, cx))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .border_1()
                .border_color(rgb(BORDER).opacity(0.65))
                .rounded(css_px(8.))
                .children(
                    [
                        ("opt-backup", Icon::Backup, "バックアップ", options.backup),
                        ("opt-reprocess", Icon::Tree, "再処理", options.reprocess),
                        (
                            "opt-coordinates",
                            Icon::Pin,
                            "座標再生成",
                            options.regenerate_coordinates,
                        ),
                        ("opt-verbose", Icon::Document, "詳細ログ", options.verbose),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (id, graphic, label, on))| {
                        let two = (compact && !stacked) || width <= 700.;
                        let fraction = if two {
                            0.5
                        } else if stacked {
                            0.25
                        } else {
                            [1.15, 0.9, 1.08, 0.9][i] / 4.03
                        };
                        let cell = div()
                            .flex()
                            .items_center()
                            .gap(css_px(7.))
                            .p(css_px(7.))
                            .w(relative(fraction))
                            .text_xs()
                            .when(i != 0 && !(two && i == 2), |d| {
                                d.border_l_1().border_color(rgb(BORDER).opacity(0.4))
                            });
                        if i == 3 {
                            return cell.child(
                                toggle_button(cx, id, label, on, |o| o.verbose = !o.verbose)
                                    .w_full()
                                    .min_h(css_px(24.)),
                            );
                        }
                        let field = div()
                            .id(id)
                            .flex()
                            .items_center()
                            .gap_2()
                            .p(css_px(3.))
                            .border_1()
                            .border_color(rgb(BORDER))
                            .rounded(css_px(5.))
                            .cursor_pointer()
                            .bg(rgb(INNER))
                            .line_height(css_px(18.))
                            .child(if on { "する" } else { "しない" })
                            .child(super::select::arrow());
                        cell.child(icon(graphic, 20.))
                            .child(div().flex_1().child(label))
                            .child(super::select::field(
                                field,
                                vec!["しない".to_owned(), "する".to_owned()],
                                usize::from(on),
                                cx,
                                move |app, slot, _| {
                                    let options = &mut app.state.crawl_options;
                                    match i {
                                        0 => options.backup = slot == 1,
                                        1 => options.reprocess = slot == 1,
                                        _ => options.regenerate_coordinates = slot == 1,
                                    }
                                },
                            ))
                    }),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(css_px(7.))
                .child(icon(Icon::Folder, 21.))
                .child(field_label("イベント保存先").text_size(css_px(11.)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(app.crawl_output_input.clone()),
                )
                .child(
                    div()
                        .id("open-output")
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .h(css_px(28.))
                        .px(css_px(6.))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .rounded(css_px(7.))
                        .bg(gradient(180., TOP, INNER))
                        .hover(|s| s.border_color(rgb(0x9b83e7)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            let dir = this.crawl_output_input.read(cx).text().to_string();
                            if let Err(err) = open_folder_in_os(&dir) {
                                this.state.set_error(err);
                                cx.notify();
                            }
                        }))
                        .child(icon(Icon::Folder, 21.)),
                )
                .child(help_trigger("help-crawl-output", HELP_CRAWL_OUTPUT, cx)),
        );

    // Step 4: AIモデル設定＋個別再処理キュー
    let step4_panel = card()
        .when(!stacked, |d| d.flex_1())
        .flex()
        .flex_col()
        .gap(css_px(9.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .min_h(css_px(30.))
                .child(step_heading(
                    compact,
                    "4",
                    "AIモデル設定",
                    Some(("help-crawl-models", HELP_CRAWL_MODELS)),
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(css_px(8.))
                        .text_xs()
                        .child("プリセット：")
                        .child(select_field(
                            app,
                            Choice::Preset,
                            div()
                                .id("preset-select")
                                .line_height(css_px(18.))
                                .max_w(css_px(145.))
                                .truncate()
                                .rounded(css_px(5.))
                                .bg(rgb(INNER))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .px(css_px(7.))
                                .py(css_px(5.))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(if app.crawl_ui.preset_selected.is_empty() {
                                    "標準設定".to_owned()
                                } else {
                                    app.crawl_ui.preset_selected.clone()
                                })
                                .child(super::select::arrow()),
                            cx,
                        )),
                ),
        )
        .child(model_summary_table(app, width, cx))
        .child(
            div()
                .flex()
                .gap(css_px(10.))
                .mt(css_px(5.))
                .child(
                    action("btn-q-open-settings", "詳細設定")
                        .flex_1()
                        .min_h(css_px(45.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.crawl_ui.details = Some(None);
                            this.crawl_ui.dialog_scroll = Default::default();

                            cx.notify();
                        })),
                )
                .child(
                    action("save-model-preset", "プリセットとして保存")
                        .flex_1()
                        .min_h(css_px(45.))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.crawl_ui.presets = true;
                            if let Some(input) = &this.crawl_ui.preset_name {
                                window
                                    .focus(&gpui::Focusable::focus_handle(input.read(cx), cx), cx);
                            }
                            cx.notify();
                        })),
                ),
        );

    let reprocess_panel = panel()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child("巡回URLを下見"))
                .child(
                    div()
                        .id("preview-url")
                        .cursor_pointer()
                        .text_color(rgb(ACCENT))
                        .child(
                            parse_urls(&form.urls)
                                .0
                                .into_iter()
                                .next()
                                .unwrap_or_else(|| "URLを入力してください".into()),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let url = parse_urls(&this.crawl_form(cx).urls)
                                .0
                                .into_iter()
                                .next()
                                .unwrap_or_default();
                            let job = this.state.enqueue_site_preview(&url);
                            this.after_enqueue("サイト解析の下見", job, cx);
                            this.crawl_ui.tools = false;
                        })),
                ),
        )
        .child(
            div().flex().items_center().justify_between().gap_2().child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT_PRIMARY))
                            .child("再処理キュー（X URL / 画像）"),
                    )
                    .child(help_trigger(
                        "help-crawl-reprocess",
                        HELP_CRAWL_REPROCESS,
                        cx,
                    )),
            ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(app.reprocess_url_input.clone()),
                )
                .child(
                    command("btn-q-reprocess-url", "X URL 再処理")
                        .text_xs()
                        .on_click(cx.listener(|this, _, _, cx| {
                            let url = this.reprocess_url_input.read(cx).text().to_string();
                            let job = this.state.enqueue_reprocess_x_url(&url);
                            this.after_enqueue("X URL 再処理", job, cx);
                        })),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(app.reprocess_image_input.clone()),
                )
                .child(
                    command("btn-q-reprocess-img", "画像再解析")
                        .text_xs()
                        .on_click(cx.listener(|this, _, _, cx| {
                            let img = this.reprocess_image_input.read(cx).text().to_string();
                            let job = this.state.enqueue_reprocess_image(&img);
                            this.after_enqueue("画像再解析", job, cx);
                        })),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    command("btn-q-validate", "入力検証")
                        .text_xs()
                        .when(!run_ready, |b| b.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(error) = this.crawl_ui.source_error(cx) {
                                this.state.set_error(error);
                                cx.notify();
                                return;
                            }
                            let form = this.crawl_form(cx);
                            let job = this.state.enqueue_validate_crawl(&form);
                            this.after_enqueue("入力検証", job, cx);
                        })),
                )
                .child(
                    command("btn-q-x-catalog", "Xおしながきのみ収集")
                        .text_xs()
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(error) = this.crawl_ui.source_error(cx) {
                                this.state.set_error(error);
                                cx.notify();
                                return;
                            }
                            let form = this.crawl_form(cx);
                            let job = this.state.enqueue_extract_catalogs(&form);
                            this.after_enqueue("X おしながき収集", job, cx);
                        })),
                )
                .child(
                    command("btn-q-ping", "疎通テスト (Ping)")
                        .text_xs()
                        .on_click(cx.listener(|this, _, _, cx| {
                            let job = this.state.enqueue_job(Kind::Ping, json!({}), 1);
                            this.after_enqueue("Ping", job, cx);
                        })),
                ),
        );

    // 実行バー（旧 UI の crawl-run-bar 再現）
    // 旧版では取得失敗も利用可否が未確定の状態。失敗理由は検索欄に残す。
    let checked_mode = match &app.state.settings.probe {
        ProbeState::Done {
            mode: checked,
            probe,
        } if checked == mode => probe.mode(mode),
        _ => None,
    };
    let grok_pending = grok_active && checked_mode.is_none();
    let pending = (!options.reprocess
        && !matches!(app.state.extras.catalog, CatalogState::Done(_)))
        || grok_pending;
    let unavailable = grok_active && checked_mode.is_some_and(|status| !status.available);
    if unavailable {
        let reason = checked_mode
            .and_then(|status| status.reason.as_deref())
            .unwrap_or("利用できません");
        check.errors.insert(0, format!("Grok {mode}: {reason}"));
    }
    let ready = check.is_ok() && !pending;
    // 旧 refreshGrokAvailability は検索欄だけを書き換える。実行バーは
    // updateCrawlSettingsStatus の呼出時（フォームの変更・実行時）に再検証する。
    // 実行可否と警告一覧は常に最新の判定を使用し、診断文の更新のみ分ける。
    if grok_pending || app.crawl_ui.probe_form.is_some() {
        let mut fields = vec![
            form.output_dir.clone(),
            form.event_date.clone(),
            form.days_before.clone(),
            form.days_after.clone(),
        ];
        fields.extend(
            app.crawl_ui
                .rows
                .iter()
                .flat_map(|row| row.fields.iter())
                .map(|field| field.read(cx).text().to_owned()),
        );
        for role in &app.state.settings.roles {
            for slot in [&role.primary, &role.fallback] {
                fields.extend([
                    slot.provider.clone(),
                    slot.model.clone(),
                    slot.effort.clone(),
                ]);
            }
        }
        let current = (options.clone(), fields);
        if grok_pending {
            app.crawl_ui.probe_form = Some(current);
        } else if app.crawl_ui.probe_form.as_ref() != Some(&current) {
            app.crawl_ui.probe_form = None;
        }
    }
    let check_message = if grok_pending || app.crawl_ui.probe_form.is_some() {
        "モデル・認証確認中 / Grok利用可否を確認中".into()
    } else if pending {
        "モデル・認証確認中 / 実行時確認が必要".into()
    } else if !check.errors.is_empty() {
        check.errors.join(" / ")
    } else if !check.warnings.is_empty() {
        format!("実行可能（{}）", check.warnings.join(" / "))
    } else {
        "実行可能".into()
    };
    let check_badge = div()
        .line_height(css_px(17.4))
        .text_xs()
        .bg(rgb(TOP))
        .rounded(css_px(7.))
        .border_1()
        .border_color(rgb(BORDER))
        .px(css_px(if compact { 8. } else { 12. }))
        .py(css_px(if compact { 6. } else { 8. }))
        .text_color(rgb(TEXT_PRIMARY))
        .child(check_message);

    let run_error = check.errors.first().cloned();
    let run_bar = card()
        .id("run-bar")
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(css_px(10.))
        .mt(css_px(4.))
        .py(css_px(9.))
        .bg(gradient(115., TOP, PANEL))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, _, _, cx| {
                this.crawl_ui.tools = !this.crawl_ui.tools;
                this.state.refresh_queue();
                cx.notify();
            }),
        )
        .child(
            div()
                .flex_none()
                .size(css_px(42.))
                .rounded_full()
                .border(css_px(3.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(css_px(25.))
                .font_weight(gpui::FontWeight::BOLD)
                .border_color(rgb(if running {
                    0xb29bff
                } else if ready {
                    0x80c94e
                } else {
                    0xd4a94b
                }))
                .bg(if running {
                    gradient(180., 0x6651a6, 0x382665)
                } else if ready {
                    gradient(180., 0x638a47, 0x284325)
                } else {
                    gradient(180., 0x8d7134, 0x58421d)
                })
                .when(ready && !running, |d| d.child(icon(Icon::Check, 29.)))
                .when(!ready || running, |d| {
                    d.child(if running { "…" } else { "!" })
                }),
        )
        .child(
            div()
                .flex_none()
                .font_weight(gpui::FontWeight::BOLD)
                .text_size(css_px(18.))
                .mr(css_px(8.))
                .child(if running {
                    "実行中"
                } else if ready {
                    "実行準備"
                } else if pending && run_ready && !unavailable {
                    "確認中"
                } else {
                    "設定確認が必要"
                }),
        )
        .child(
            div()
                .w(css_px(210.))
                .line_height(css_px(17.4))
                .rounded(css_px(7.))
                .border_1()
                .border_color(rgb(BORDER))
                .bg(rgb(TOP))
                .px(css_px(if compact { 8. } else { 12. }))
                .py(css_px(if compact { 6. } else { 8. }))
                .text_xs()
                .child(
                    event_display
                        .clone()
                        .unwrap_or_else(|| "イベント未選択".into()),
                ),
        )
        .child(div().flex_1().min_w_0().child(check_badge))
        .child(
            action("btn-q-crawl", "実行開始")
                .min_w(css_px(if compact { 180. } else { 220. }))
                .min_h(css_px(48.))
                .text_size(css_px(20.))
                .font_weight(gpui::FontWeight::BOLD)
                .border_color(rgb(0xbe9cfb))
                .bg(gradient(180., 0x9666ff, 0x5826f4))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.crawl_ui.probe_form = None;
                    if let Some(error) = &run_error {
                        this.state
                            .set_error(format!("巡回・解析を開始できません: {error}"));
                        cx.notify();
                        return;
                    }
                    let form = this.crawl_form(cx);
                    if !this.save_models_for_run(cx) {
                        return;
                    }
                    let job = this.state.enqueue_run_pipeline(&form);
                    this.after_enqueue("巡回・解析", job, cx);
                })),
        );
    let tools_bar = div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .id("queue-concurrency")
                .cursor_pointer()
                .text_xs()
                .child(format!("並列数  {concurrency}"))
                .on_scroll(cx.listener(|this, ev: &gpui::ScrollEvent, _, cx| {
                    if ev.delta.pixel_delta(px(16.)).y > px(0.) {
                        this.worker_concurrency = (this.worker_concurrency + 1).min(8);
                    } else {
                        this.worker_concurrency = this.worker_concurrency.saturating_sub(1).max(1);
                    }
                    cx.stop_propagation();
                    cx.notify();
                })),
        )
        .when(!running && pending_count > 0, |el| {
            el.child(
                div()
                    .id("resume-queue")
                    .cursor_pointer()
                    .text_color(rgb(ACCENT))
                    .child(format!("待機キュー開始 ({pending_count})"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        match this.state.start_queue_worker(this.worker_concurrency) {
                            Ok(true) => this.schedule_worker_poll(cx),
                            Ok(false) => this.state.set_info("ワーカーはすでに実行中です"),
                            Err(e) => this.state.set_error(format!("{e}")),
                        }
                        cx.notify();
                    })),
            )
        })
        .when(pending_count > 0, |el| {
            el.child(
                div()
                    .id("cancel-queue")
                    .cursor_pointer()
                    .text_color(rgb(DANGER))
                    .child("待機をキャンセル")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        for id in &pending_job_ids {
                            if let Err(e) = this.state.cancel_job(*id) {
                                this.state.set_error(format!("{e}"));
                                break;
                            }
                        }
                        cx.notify();
                    })),
            )
        });

    let header = div()
        .flex()
        .items_center()
        .flex_none()
        .justify_between()
        .flex_wrap()
        .gap(css_px(12.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(css_px(10.))
                .child(
                    div()
                        .size(css_px(48.))
                        .rounded(css_px(14.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(gradient(135., 0x6559a6, 0x292750))
                        .text_size(css_px(30.))
                        .text_color(rgb(0xe8e2ff))
                        .child(icon(Icon::Play, 30.)),
                )
                .child(
                    div()
                        .text_size(css_px(24.))
                        .line_height(css_px(36.))
                        .py_2()
                        .font_weight(gpui::FontWeight(750.))
                        .child("クロール実行"),
                )
                .child(help_trigger("help-crawl-overview", HELP_CRAWL_OVERVIEW, cx)),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(css_px(10.))
                .child(
                    action("btn-q-reset-form", "設定の読み込み").on_click(cx.listener(
                        |this, _, _, cx| {
                            load_options(this, cx);
                            cx.notify();
                        },
                    )),
                )
                .child(action("btn-q-save", "設定の保存").on_click(cx.listener(
                    |this, _, _, cx| {
                        save_options(this, cx);
                        cx.notify();
                    },
                )))
                .child(
                    action("btn-q-presets", "プリセット管理").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.crawl_ui.presets = !this.crawl_ui.presets;
                            cx.notify();
                        },
                    )),
                ),
        );
    let event_bar = card()
        .flex_row()
        .when(stacked, |d| d.flex_wrap())
        .items_center()
        .gap_x(css_px(16.))
        .gap_y(css_px(12.))
        .min_h(css_px(59.))
        .py(css_px(9.))
        .rounded(css_px(9.))
        .bg(gradient(110., TOP, PANEL))
        .child(
            div()
                .flex_none()
                .w(css_px(46.))
                .h(css_px(42.))
                .rounded(css_px(7.))
                .bg(gradient(135., 0x4b89db, 0x7e95c5))
                .flex()
                .items_center()
                .justify_center()
                .text_size(css_px(30.))
                .child(icon(Icon::Calendar, 30.)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_x(css_px(if stacked { 14. } else { 24. }))
                .gap_y(css_px(12.))
                .child(
                    div()
                        .when(!stacked, |d| d.flex_basis(relative(0.43)))
                        .gap(css_px(2.))
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(css_px(16.))
                                .line_height(css_px(20.))
                                .font_weight(gpui::FontWeight::BOLD)
                                .child(if form.event_name.is_empty() {
                                    "サイドバーでイベントを選択してください".to_owned()
                                } else {
                                    form.event_name.clone()
                                }),
                        )
                        .when_some(app.state.current_event.as_ref(), |d, loaded| {
                            d.child(
                                div()
                                    .text_size(css_px(13.))
                                    .line_height(css_px(18.))
                                    .text_color(rgb(TEXT_SECONDARY))
                                    .child(loaded.document.event().text("venue").to_string()),
                            )
                        }),
                )
                .when(app.state.current_event.is_some(), |d| {
                    d.child(
                        div()
                            .border_l_1()
                            .border_color(rgb(BORDER))
                            .pl(css_px(if stacked { 14. } else { 24. }))
                            .text_size(css_px(14.))
                            .line_height(css_px(20.))
                            .min_w(css_px(190.))
                            .flex()
                            .items_center()
                            .gap(css_px(10.))
                            .child(icon(Icon::Calendar, 24.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(css_px(11.))
                                            .line_height(css_px(15.))
                                            .text_color(rgb(TEXT_SECONDARY))
                                            .child("開催日"),
                                    )
                                    .child(
                                        parse_event_date(&form.event_date)
                                            .map(|date| date.format("%Y年%-m月%-d日").to_string())
                                            .unwrap_or_else(|| "未設定".into()),
                                    ),
                            ),
                    )
                }),
        )
        .child(
            action("edit-event", "イベント情報を編集")
                .border_color(rgb(0x7866b0))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(idx) = this.state.selected_event_index {
                        if let Some(event) = this.state.events.get(idx) {
                            this.crawl_ui.edit_event = Some(
                                [event.name.clone(), event.date.clone(), event.venue.clone()]
                                    .map(|v| cx.new(|cx| TextInput::new("", cx).with_value(v))),
                            );
                            cx.notify();
                        }
                    } else {
                        this.state
                            .set_error("サイドバーでイベントを選択してください");
                        cx.notify();
                    }
                })),
        );
    let grid = div()
        .id("queue-form-scroll")
        .track_scroll(&app.crawl_ui.scroll)
        .pr(css_px(16.))
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(css_px(13.))
        .when(!app.crawl_ui.tools, |d| {
            d.child(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .when(stacked, |d| d.flex_col())
                    .gap(css_px(13.))
                    .child(
                        div()
                            .when(!stacked, |d| {
                                let mut col = d.flex_1();
                                col.style().flex_grow = Some(if compact { 1.35 } else { 1.46 });
                                col
                            })
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(css_px(13.))
                            .child(step1_panel)
                            .child(step2_panel)
                            .child(step3_panel),
                    )
                    .child(
                        div()
                            .when(!stacked, |d| d.flex_1())
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(css_px(13.))
                            .child(step4_panel),
                    ),
            )
        })
        .when(app.crawl_ui.tools, |d| {
            d.child(tools_bar).child(reprocess_panel)
        })
        .when(
            app.crawl_ui.tools && (!check.errors.is_empty() || !check.warnings.is_empty()),
            |el| {
                el.child(
                    div()
                        .id("crawl-check")
                        .p_2()
                        .rounded_md()
                        .bg(rgb(BG_ELEVATED))
                        .border_1()
                        .border_color(rgb(if run_ready { WARNING } else { DANGER }))
                        .flex()
                        .flex_col()
                        .gap(css_px(2.0))
                        .children(check.errors.iter().map(|error| {
                            div()
                                .text_xs()
                                .text_color(rgb(DANGER))
                                .child(format!("入力エラー: {error}"))
                        }))
                        .children(check.warnings.iter().map(|warning| {
                            div()
                                .text_xs()
                                .text_color(rgb(WARNING))
                                .child(format!("注意: {warning}"))
                        })),
                )
            },
        );
    div().relative().size_full().flex().flex_col().pt(css_px(14.)).px(css_px(18.)).pb(css_px(18.)).gap(css_px(14.)).bg(gradient(180.,0x142235,0x091421))
        .child(header).child(event_bar).child(grid)
        // 実行バー
        .child(crate::scrollbar::render(app.crawl_ui.scroll.clone(),cx))
        .child(run_bar)
        // 右クリックで開くジョブ一覧と実行ログ。
        .when(app.crawl_ui.tools,|d|d.child(
            div()
                .h(css_px(210.0))
                .flex_none()
                .min_h_0()
                .flex()
                .flex_row()
                .child(
                    div()
                        .id("queue-jobs-scroll")
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_y_scroll()
                        .p_3()
                        .bg(rgb(BG_BASE))
                        .border_r_1()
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
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child(format!("キュージョブ ({} 件)", jobs.len())),
                                )
                                .child(
                                    command("btn-q-all-logs", "全ログ表示")
                                        .text_xs()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.state.selected_job_id = None;
                                            this.state.refresh_queue();
                                            cx.notify();
                                        })),
                                ),
                        )
                        .when(jobs.is_empty(), |el| {
                            el.child(
                                div()
                                    .p_4()
                                    .text_sm()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child("登録済みジョブはありません"),
                            )
                        })
                        .children(jobs.into_iter().map(|job| {
                            let job_id = job.id;
                            let is_sel = selected_job == Some(job_id);
                            let can_cancel = matches!(job.state.as_str(), "queued" | "retry");
                            let unsuccessful =
                                matches!(job.state.as_str(), "failed" | "cancelled");
                            let requires_new_input = unsuccessful && job.requires_new_input();
                            let can_retry = unsuccessful && !requires_new_input;
                            div()
                                .id(("job-row", job_id as usize))
                                .p_2()
                                .rounded_md()
                                .bg(if is_sel {
                                    rgb(BG_SELECTED)
                                } else {
                                    rgb(BG_SURFACE)
                                })
                                .border_1()
                                .border_color(rgb(if is_sel { ACCENT } else { BORDER_SUBTLE }))
                                .hover(|s| s.bg(rgb(BG_HOVER)))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.state.selected_job_id = Some(job_id);
                                    this.state.refresh_queue();
                                    cx.notify();
                                }))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(css_px(2.0))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(gpui::FontWeight::BOLD)
                                                        .text_color(rgb(TEXT_PRIMARY))
                                                        .child(format!("#{job_id} {}", job.kind)),
                                                )
                                                .child(badge(
                                                    job.state.clone(),
                                                    job_state_color(&job.state),
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(TEXT_MUTED))
                                                .overflow_hidden()
                                                .child(format!(
                                                    "試行 {}/{} | 対象: {}",
                                                    job.attempt, job.max_attempts, job.resource
                                                )),
                                        )
                                        .when(requires_new_input, |d| {
                                            d.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(WARNING))
                                                    .child("外部処理の結果を確認してから、入力欄で改めて予約してください"),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .when(can_retry, |d| {
                                            d.child(
                                                command(("btn-retry", job_id as usize), "再試行")
                                                    .text_xs()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        match this.state.retry_job(job_id) {
                                                            Ok(true) => this.state.set_info(format!(
                                                                "ジョブ #{job_id} を再試行待ちにしました"
                                                            )),
                                                            Ok(false) => this
                                                                .state
                                                                .set_info("再試行できませんでした"),
                                                            Err(e) => {
                                                                this.state.set_error(format!("{e}"))
                                                            }
                                                        }
                                                        cx.notify();
                                                    })),
                                            )
                                        })
                                        .when(can_cancel, |d| {
                                            d.child(
                                                command(("btn-cancel", job_id as usize), "取消")
                                                    .text_xs()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        match this.state.cancel_job(job_id) {
                                                            Ok(true) => this.state.set_info(format!(
                                                                "ジョブ #{job_id} をキャンセルしました"
                                                            )),
                                                            Ok(false) => this
                                                                .state
                                                                .set_info("キャンセルできませんでした"),
                                                            Err(e) => {
                                                                this.state.set_error(format!("{e}"))
                                                            }
                                                        }
                                                        cx.notify();
                                                    })),
                                            )
                                        }),
                                )
                        })),
                )
                .child(
                    div()
                        .id("queue-logs-scroll")
                        .w(css_px(460.0))
                        .flex_none()
                        .h_full()
                        .overflow_y_scroll()
                        .p_3()
                        .bg(rgb(BG_SURFACE))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(match selected_job {
                                    Some(id) => format!("実行ログ（ジョブ #{id}）"),
                                    None => format!("実行ログ（全ジョブ: {} 件）", logs.len()),
                                }),
                        )
                        .child(
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(rgb(BG_ELEVATED))
                                .border_1()
                                .border_color(rgb(BORDER_SUBTLE))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .when(logs.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(TEXT_MUTED))
                                            .child("ログはまだありません"),
                                    )
                                })
                                .children(logs.into_iter().rev().take(120).map(
                                    |(jid, _at, level, msg)| {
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
                                    },
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child("X URL 再処理履歴（直近 80 件）"),
                                )
                                .child(
                                    div()
                                        .id("reprocess-history")
                                        .p_2()
                                        .rounded_md()
                                        .bg(rgb(BG_BASE))
                                        .border_1()
                                        .border_color(rgb(BORDER_SUBTLE))
                                        .flex()
                                        .flex_col()
                                        .gap(css_px(2.0))
                                        .when(history_lines.is_empty(), |d| {
                                            d.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(TEXT_MUTED))
                                                    .child("保存された再処理履歴はありません"),
                                            )
                                        })
                                        .children(history_lines.into_iter().map(|(state, line)| {
                                            let color = match state {
                                                ReprocessState::Succeeded => rgb(SUCCESS),
                                                ReprocessState::Failed => rgb(DANGER),
                                                ReprocessState::Running => rgb(ACCENT),
                                                ReprocessState::Accepted => rgb(WARNING),
                                            };
                                            div().text_xs().text_color(color).child(line)
                                        })),
                                ),
                        ),
                ),
        ))
        .children(dialog(app,window,cx))
        .into_any_element()
}
