//! Event AutoPin デスクトップアプリの状態・ドメイン操作・永続化コントローラ。
//! GUI フレームワーク非依存で単体テスト可能な責務をここに集約する。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::{Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::features::{Extras, persist_job_result};
use crate::mobile_sync::{SyncSessionHandle, SyncUi};
use anyhow::{Context, Result, ensure};
use chrono::Datelike;
use eap_core::circle_master::CUT_KIND_DEFAULT;
use eap_core::config::ConfigView;
use eap_core::desktop_config::DesktopConfig;
use eap_core::event::{Circle, EventDocument, ItemField};
use eap_core::fingerprint::ExpectedBase;
use eap_core::history_search::{HistorySearchResponse, Ymd, normalize_search_text};
use eap_core::identity::sha256_hex;
use eap_core::json::JsonStyle;
use eap_core::llm_settings::{ROLES, Which, apply_grok_search, role_label};
use eap_core::pin::{CalibrationPoint, Pin, upsert_calibration_point};
use eap_core::purchase::PurchaseStatus;
use eap_core::purchase_history::{is_known_purchased, purchased_keys};
use eap_core::record::Record;
use eap_core::reprocess_history::{HistoryEntry, ReprocessRecord, ReprocessState, safe_post_url};
use eap_core::row_theme::priority_option;
use eap_pipeline::crawl::{
    CrawlForm, CrawlOptions, DEFAULT_DAYS_AFTER, DEFAULT_DAYS_BEFORE, ReprocessTarget,
    event_source_urls, reprocess_payload, result_log_lines,
};
use eap_pipeline::export::{
    FullSyncZipParams, MobileZipParams, create_mobile_full_sync_zip, create_mobile_zip,
};
use eap_pipeline::grok_probe::probe_grok_search;
use eap_pipeline::queue::{Job, JobDetail, Kind, Queue, run_job};
use eap_pipeline::sync::distribution;
use eap_store::DataRoot;
use eap_store::circle_master_store::{CircleMasterStore, CutRegistration};
use eap_store::config_store::{ConfigStore, load_desktop_config, save_desktop_config};
use eap_store::cookie::scan_directory as scan_cookie_directory;
use eap_store::env_file::{EVENT_MONITOR_PATH_KEY, EnvFile, EnvKeys};
use eap_store::event_monitor;
use eap_store::events::{EventEntry, EventStore, LoadedEvent, SaveOptions, save_event};
use eap_store::generations::GenerationPolicy;
use eap_store::reprocess_log;
use serde_json::{Map, Value, json};

use crate::settings_model::{ProbeSlot, ProbeState, SettingsModel};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Queue,
    Circles,
    Map,
    History,
    Mobile,
    Settings,
    CatalogNotices,
}

impl ActiveTab {
    pub const ALL: [Self; 7] = [
        Self::Queue,
        Self::Circles,
        Self::Map,
        Self::History,
        Self::Mobile,
        Self::Settings,
        Self::CatalogNotices,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Queue => "クロール実行",
            Self::Circles => "サークルリスト編集",
            Self::Map => "マップ編集",
            Self::History => "過去出展検索",
            Self::Mobile => "モバイル連携",
            Self::Settings => "設定",
            Self::CatalogNotices => "お品書き",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventSortOrder {
    CreatedDesc,
    #[default]
    DateDesc,
    DateAsc,
    NameAsc,
}

impl EventSortOrder {
    pub const ALL: [Self; 4] = [
        Self::CreatedDesc,
        Self::DateDesc,
        Self::DateAsc,
        Self::NameAsc,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::CreatedDesc => "作成日(新しい順)",
            Self::DateDesc => "開催日(新しい順)",
            Self::DateAsc => "開催日(古い順)",
            Self::NameAsc => "名前(A→Z)",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::CreatedDesc => Self::DateDesc,
            Self::DateDesc => Self::DateAsc,
            Self::DateAsc => Self::NameAsc,
            Self::NameAsc => Self::CreatedDesc,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CatalogFilter {
    #[default]
    All,
    WithPost,
    Confirmed,
    Preview,
    NeedsRecheck,
    WithoutPost,
    HasCut,
    NoCut,
}

impl CatalogFilter {
    pub const ALL: [Self; 8] = [
        Self::All,
        Self::WithPost,
        Self::Confirmed,
        Self::Preview,
        Self::NeedsRecheck,
        Self::WithoutPost,
        Self::HasCut,
        Self::NoCut,
    ];

    fn has_post(circle: &Circle) -> bool {
        let status = circle.text("catalog_status").trim();
        if status == "needs_recheck" {
            return false;
        }
        if !status.is_empty()
            || !circle.text("existing_only_status").is_empty()
            || circle.get("existing_only_status").and_then(Value::as_bool) == Some(true)
            || circle.array("item_images").is_some_and(|v| !v.is_empty())
            || circle.item_count() > 0
        {
            return true;
        }
        let memo = circle.text("memo").to_ascii_lowercase();
        memo.match_indices("http").any(|(pos, _)| {
            let Some((host, path)) = memo[pos..]
                .strip_prefix("https://")
                .or_else(|| memo[pos..].strip_prefix("http://"))
                .and_then(|rest| rest.split_once('/'))
            else {
                return false;
            };
            if !matches!(
                host,
                "twitter.com" | "www.twitter.com" | "x.com" | "www.x.com"
            ) {
                return false;
            }
            let mut segments = path.split('/');
            segments
                .next()
                .is_some_and(|u| !u.is_empty() && !u.contains(char::is_whitespace))
                && matches!(segments.next(), Some("status" | "statuses"))
                && segments
                    .next()
                    .is_some_and(|id| id.as_bytes().first().is_some_and(u8::is_ascii_digit))
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "おしながき: すべて",
            Self::WithPost => "おしながきあり",
            Self::Confirmed => "おしながき確定のみ",
            Self::Preview => "予告のみ",
            Self::WithoutPost => "おしながきなし",
            Self::HasCut => "カットあり",
            Self::NoCut => "カットなし",
            Self::NeedsRecheck => "要再確認",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextMenuAction {
    EventEdit(usize),
    EventToggleCompleted(usize),
    EventRequestDelete(usize),
    CircleInsertAfter(usize),
    CircleMarkNeedsRecheck(usize),
    CircleToggleAbsent(usize),
    CircleToggleFavorite(usize),
    CircleRequestDelete(usize),
    CircleRegisterCut(usize),
    CircleImageOpen(usize, bool),
    CircleImagePick(usize, bool),
    CircleImageRemove(usize, bool),
    CircleReprocess(usize),
    CircleOpenPriority(usize),
    CircleClearPriority(usize),
    CircleExpandItems(usize),
    MapPlacePinFor(usize),
    MapClearPinFor(usize),
    MapAddCalibrationFromPin(usize),
    MapJumpToCircle(usize),
    MapRemoveCalibration(usize),
    Custom(String),
}

#[derive(Debug, Clone)]
pub struct ContextMenuItem {
    pub label: String,
    pub action: ContextMenuAction,
    pub danger: bool,
}

#[derive(Debug, Clone)]
pub struct ContextMenuState {
    pub x: f32,
    pub y: f32,
    pub title: Option<String>,
    pub items: Vec<ContextMenuItem>,
}

#[derive(Debug, Clone, Copy)]
pub struct PriorityDropdownState {
    pub circle_index: usize,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct MapPinDragState {
    pub circle_index: usize,
    pub start_x: f64,
    pub start_y: f64,
    pub current_x: f64,
    pub current_y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircleFilter {
    All,
    NotYet,
    Bought,
    CouldntBuy,
    Skipped,
    Unpinned,
    Absent,
    NeedsRecheck,
}

impl CircleFilter {
    pub const ALL: [Self; 8] = [
        Self::All,
        Self::NotYet,
        Self::Bought,
        Self::CouldntBuy,
        Self::Skipped,
        Self::Unpinned,
        Self::Absent,
        Self::NeedsRecheck,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "すべて",
            Self::NotYet => "未購入",
            Self::Bought => "買えた",
            Self::CouldntBuy => "買えない",
            Self::Skipped => "見送り",
            Self::Unpinned => "ピン未配置",
            Self::Absent => "欠席",
            Self::NeedsRecheck => "要再確認",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MapCircleFilter {
    #[default]
    Unplaced,
    Placed,
    All,
}

impl MapCircleFilter {
    pub const ALL: [Self; 3] = [Self::Unplaced, Self::Placed, Self::All];

    pub fn label(self) -> &'static str {
        match self {
            Self::Unplaced => "未配置",
            Self::Placed => "配置済",
            Self::All => "全て",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapMode {
    PlacePin,
    SelectPin,
    AddCalibration,
}

impl MapMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::PlacePin => "ピン配置",
            Self::SelectPin => "ピン選択",
            Self::AddCalibration => "校正点登録",
        }
    }
}

#[derive(Debug, Clone)]
pub struct EventListItem {
    pub thumbnail: Option<PathBuf>,
    pub entry: EventEntry,
    pub name: String,
    pub date: String,
    pub venue: String,
    pub created_at: String,
    pub circles_count: usize,
    pub pins_count: usize,
    pub bought_count: usize,
    pub couldnt_buy_count: usize,
    pub not_yet_count: usize,
    /// 旧版のサイドバーは一覧の再集計ではなく、同期時点の購入結果を表示する。
    pub purchase_results: Option<[f32; 3]>,
    pub completed: bool,
    pub from_mobile: bool,
}

#[derive(Debug, Clone)]
pub struct MapSlot {
    pub map_number: i64,
    pub filename: String,
    pub abs_path: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct BudgetSummary {
    pub total_items: usize,
    pub planned_yen: i64,
    pub bought_yen: i64,
    pub remaining_yen: i64,
}

#[derive(Debug, Clone)]
pub struct ViewerImage {
    pub label: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ViewerState {
    pub title: String,
    pub images: Vec<ViewerImage>,
    pub current_index: usize,
    pub zoom: f32,
    /// サークルの画像を見ているとき、そのサークルの添字。
    pub circle: Option<usize>,
    /// 前後のサークルへ移るときの並び（画面に出ているサークルの添字）。
    pub circle_order: Vec<usize>,
}

impl ViewerState {
    pub fn current(&self) -> Option<&ViewerImage> {
        self.images.get(self.current_index)
    }

    pub fn next(&mut self) {
        if !self.images.is_empty() {
            self.current_index = (self.current_index + 1) % self.images.len();
        }
    }

    pub fn prev(&mut self) {
        if !self.images.is_empty() {
            self.current_index = (self.current_index + self.images.len() - 1) % self.images.len();
        }
    }

    /// 倍率の範囲（40%〜400%）。
    pub const MIN_ZOOM: f32 = 0.4;
    pub const MAX_ZOOM: f32 = 4.0;

    pub fn zoom_in(&mut self) {
        self.zoom = (self.zoom * 1.25).min(Self::MAX_ZOOM);
    }

    pub fn zoom_out(&mut self) {
        self.zoom = (self.zoom * 0.8).max(Self::MIN_ZOOM);
    }

    pub fn reset_zoom(&mut self) {
        self.zoom = 1.0;
    }
}

/// 巡回・解析の入力欄の既定値。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrawlDefaults {
    pub urls: String,
    pub output_dir: String,
    pub event_date: String,
    pub days_before: String,
    pub days_after: String,
}

#[derive(Debug, Clone)]
pub struct StatusBanner {
    pub is_error: bool,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct CircleMasterStats {
    pub total_circles: usize,
    pub default_cuts_registered: usize,
    pub default_cut_files: usize,
    pub existed: bool,
}

#[derive(Debug, Clone)]
pub struct DistributionHandle {
    pub url: String,
    pub file_name: String,
    stop_tx: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
}

impl DistributionHandle {
    pub fn stop(&self) {
        if let Ok(mut guard) = self.stop_tx.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(());
        }
    }
}

/// デスクトップアプリの主要状態。
pub struct AppState {
    pub root: DataRoot,
    pub desktop_config: DesktopConfig,
    pub(crate) desktop_config_path: PathBuf,
    pub events: Vec<EventListItem>,
    pub event_sort: EventSortOrder,
    /// イベント（フォルダ名）ごとの「買えた」頒布物の索引。他のイベントで買った記録の表示に使う。
    /// 読み込み時に作る派生値で、いつでも作り直せる。
    purchase_index: HashMap<String, HashSet<String>>,
    pub selected_event_index: Option<usize>,
    pub current_event: Option<LoadedEvent>,
    pub dirty: bool,
    pub active_tab: ActiveTab,

    // サークル・フィルタ
    pub circle_filter: CircleFilter,
    pub genre_filter: Option<String>,
    pub priority_filters: [bool; 4],
    pub check_filters: [bool; 4],
    pub catalog_filter: CatalogFilter,
    pub favorite_sort: bool,
    pub thumb_scale: u8,
    pub selected_circle_index: Option<usize>,
    pub expanded_circle_index: Option<usize>,
    pub event_memo_expanded: bool,
    pub budget_panel_expanded: bool,
    /// 頒布物の編集対象（選択中サークルの `items` の添字）。
    pub selected_item_index: Option<usize>,
    pub confirm_delete_event: bool,
    pub confirm_delete_circle: bool,

    // マップ
    pub map_slots: Vec<MapSlot>,
    pub active_map_index: usize,
    pub map_zoom: f32,
    pub map_pan_x: f32,
    pub map_pan_y: f32,
    pub map_mode: MapMode,
    pub map_color_filter: [bool; 5],
    pub map_show_pin_labels: bool,
    pub map_hovered_pin: Option<usize>,
    pub map_dragging_pin: Option<MapPinDragState>,
    pub map_pin_add_modal: Option<(f64, f64)>,
    pub map_circle_filter: MapCircleFilter,

    // 過去出展検索
    pub history_result: Option<HistorySearchResponse>,
    pub history_error: Option<String>,
    pub expanded_history_keys: HashSet<String>,

    // 共通オーバーレイ
    pub open_help_popover: Option<&'static str>,
    pub context_menu: Option<ContextMenuState>,
    pub priority_dropdown: Option<PriorityDropdownState>,

    // キュー・ログ
    pub queue_path: PathBuf,
    pub queue_jobs: Vec<JobDetail>,
    pub selected_job_id: Option<i64>,
    pub queue_logs: Vec<(i64, i64, String, String)>,
    /// X URL 再処理の履歴（`logs/eventtrail_studio.log`、新しい順ではなく記録順）。
    pub reprocess_history: Vec<HistoryEntry>,
    pub worker_running: Arc<AtomicBool>,
    pub worker_message: Arc<Mutex<Option<String>>>,
    /// 巡回・解析の収集オプション（イベントを切り替えるたびに保存値から読み直す）。
    pub crawl_options: CrawlOptions,

    // モバイル同期
    pub sync_session: Option<SyncSessionHandle>,
    pub legacy_sync: Option<crate::legacy_sync::LegacySync>,
    pub(crate) legacy_sync_poll_active: bool,
    pub distribution_server: Option<DistributionHandle>,
    pub local_ip: Ipv4Addr,
    pub last_export_report: Option<String>,
    pub sync_ui: SyncUi,

    // 設定・マスター
    pub config_yaml_raw: String,
    pub settings: SettingsModel,
    pub grok_probe: ProbeSlot,
    pub env_keys: EnvKeys,
    pub circle_master_stats: CircleMasterStats,
    /// モデル一覧・自己更新・サイト解析プレビューなど、追加機能の状態。
    pub extras: Extras,
    /// `AppState::load`（全イベントの読み込み・集計・設定の読み込み）にかかった時間（ミリ秒）。性能計測用。
    pub load_ms: f64,

    // 画像ビューア・ステータス
    pub viewer: Option<ViewerState>,
    pub banner: Option<StatusBanner>,
}

impl AppState {
    pub fn load(project_root: PathBuf) -> Self {
        let config_path = project_root.join("desktop.config.json");
        Self::load_with_desktop_config(project_root, config_path)
    }

    pub fn load_with_desktop_config(project_root: PathBuf, desktop_config_path: PathBuf) -> Self {
        let started = std::time::Instant::now();
        let root = DataRoot::new(&project_root);
        let default_root_str = project_root.to_string_lossy().into_owned();
        let desktop_config = load_desktop_config(&desktop_config_path, &default_root_str)
            .unwrap_or_else(|_| DesktopConfig::new(&default_root_str));
        let queue_path = root.runtime_dir().join("queue.sqlite");
        let local_ip = detect_local_ipv4();
        let thumb_scale = desktop_config
            .extra
            .get("circleThumbScale")
            .and_then(Value::as_u64)
            .unwrap_or_default()
            .min(2) as u8;

        let mut state = Self {
            root,
            desktop_config,
            desktop_config_path,
            events: Vec::new(),
            event_sort: EventSortOrder::CreatedDesc,
            purchase_index: HashMap::new(),
            selected_event_index: None,
            current_event: None,
            dirty: false,
            active_tab: ActiveTab::Queue,
            circle_filter: CircleFilter::All,
            genre_filter: None,
            priority_filters: [true; 4],
            check_filters: [true; 4],
            catalog_filter: CatalogFilter::All,
            favorite_sort: false,
            thumb_scale,
            selected_circle_index: None,
            expanded_circle_index: None,
            event_memo_expanded: false,
            budget_panel_expanded: false,
            selected_item_index: None,
            confirm_delete_event: false,
            confirm_delete_circle: false,
            map_slots: Vec::new(),
            active_map_index: 0,
            map_zoom: 1.0,
            map_pan_x: 0.0,
            map_pan_y: 0.0,
            map_mode: MapMode::SelectPin,
            map_color_filter: [true; 5],
            map_show_pin_labels: false,
            map_hovered_pin: None,
            map_dragging_pin: None,
            map_pin_add_modal: None,
            map_circle_filter: MapCircleFilter::Unplaced,
            history_result: None,
            history_error: None,
            expanded_history_keys: HashSet::new(),
            open_help_popover: None,
            context_menu: None,
            priority_dropdown: None,
            queue_path,
            queue_jobs: Vec::new(),
            selected_job_id: None,
            queue_logs: Vec::new(),
            reprocess_history: Vec::new(),
            worker_running: Arc::new(AtomicBool::new(false)),
            worker_message: Arc::new(Mutex::new(None)),
            crawl_options: CrawlOptions::default(),
            sync_session: None,
            legacy_sync: None,
            legacy_sync_poll_active: false,
            distribution_server: None,
            local_ip,
            last_export_report: None,
            sync_ui: SyncUi::default(),
            config_yaml_raw: String::new(),
            settings: SettingsModel::default(),
            grok_probe: ProbeSlot::default(),
            env_keys: EnvKeys::default(),
            circle_master_stats: CircleMasterStats::default(),
            extras: Extras::default(),
            load_ms: 0.0,
            viewer: None,
            banner: None,
        };

        state.reload_all();
        state.reset_crawl_options();
        state.reload_preview();
        state.load_ms = started.elapsed().as_secs_f64() * 1000.0;
        state
    }

    pub fn set_info(&mut self, text: impl Into<String>) {
        self.banner = Some(StatusBanner {
            is_error: false,
            text: text.into(),
        });
    }

    pub fn set_error(&mut self, text: impl Into<String>) {
        self.banner = Some(StatusBanner {
            is_error: true,
            text: text.into(),
        });
    }

    pub fn reload_all(&mut self) {
        self.reload_events();
        self.reload_settings();
        self.refresh_queue();
        if self.selected_event_index.is_none() && !self.events.is_empty() {
            let _ = self.select_event(0);
        }
    }

    pub fn reload_events(&mut self) {
        let store = EventStore::new(self.root.events_dir());
        let Ok(entries) = store.list() else {
            self.events.clear();
            return;
        };
        let mut items = Vec::with_capacity(entries.len());
        let mut purchase_index = HashMap::with_capacity(entries.len());
        for entry in entries {
            if let Ok(loaded) = store.load(&entry) {
                purchase_index.insert(entry.dir_name.clone(), purchased_keys(&loaded.document));
                let summary = loaded.document.summary();
                let name = {
                    let n = loaded.document.event_name().trim();
                    if n.is_empty() {
                        entry.dir_name.clone()
                    } else {
                        n.to_string()
                    }
                };
                let date = loaded.document.event_date().to_string();
                let venue = loaded.document.event().text("venue").to_string();
                let created_at = loaded.document.event().text("created_at").to_string();
                let completed = loaded
                    .document
                    .event()
                    .get("completed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let from_mobile = loaded
                    .document
                    .event()
                    .get("from_mobile")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || matches!(
                        loaded.document.event().text("source"),
                        "mobile" | "mobile_import"
                    )
                    || loaded.document.metadata().text("source") == "mobile_import"
                    || loaded
                        .document
                        .extra()
                        .get("from_mobile")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                let image = Path::new(loaded.document.event().text("event_image"));
                let thumbnail = (!image.as_os_str().is_empty()
                    && image
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_))))
                .then(|| entry.dir.join(image))
                .filter(|p| p.is_file());
                let purchase_results = loaded
                    .document
                    .metadata()
                    .get("purchase_results")
                    .or_else(|| loaded.document.event().get("purchase_results"))
                    .and_then(|stats| {
                        let total = stats.get("total")?.as_u64()?;
                        (total > 0).then(|| {
                            ["bought", "couldnt_buy", "remaining"].map(|key| {
                                let n = stats.get(key).and_then(Value::as_u64).unwrap_or(0);
                                n.min(total) as f32 / total as f32
                            })
                        })
                    });
                items.push(EventListItem {
                    thumbnail,
                    entry,
                    name,
                    date,
                    venue,
                    created_at,
                    circles_count: summary.circles,
                    pins_count: summary.pins,
                    bought_count: summary.circle_status.get(PurchaseStatus::Bought),
                    couldnt_buy_count: summary.circle_status.get(PurchaseStatus::CouldntBuy),
                    not_yet_count: summary.circle_status.get(PurchaseStatus::NotYet),
                    purchase_results,
                    completed,
                    from_mobile,
                });
            }
        }
        self.events = items;
        self.purchase_index = purchase_index;
        self.sort_events();
    }

    pub fn sort_events(&mut self) {
        let sort = self.event_sort;
        self.events.sort_by(|a, b| match sort {
            EventSortOrder::CreatedDesc => b
                .created_at
                .cmp(&a.created_at)
                .then_with(|| b.date.cmp(&a.date))
                .then_with(|| a.entry.dir_name.cmp(&b.entry.dir_name)),
            EventSortOrder::DateDesc => b
                .date
                .cmp(&a.date)
                .then_with(|| a.entry.dir_name.cmp(&b.entry.dir_name)),
            EventSortOrder::DateAsc => {
                // 空の日付は末尾へ
                match (a.date.is_empty(), b.date.is_empty()) {
                    (true, false) => std::cmp::Ordering::Greater,
                    (false, true) => std::cmp::Ordering::Less,
                    _ => a
                        .date
                        .cmp(&b.date)
                        .then_with(|| a.entry.dir_name.cmp(&b.entry.dir_name)),
                }
            }
            EventSortOrder::NameAsc => a
                .name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.entry.dir_name.cmp(&b.entry.dir_name)),
        });
        if let Some(dir_name) = self
            .current_event
            .as_ref()
            .map(|ev| ev.entry.dir_name.clone())
        {
            self.selected_event_index = self
                .events
                .iter()
                .position(|item| item.entry.dir_name == dir_name);
        }
    }

    pub fn set_event_sort(&mut self, sort: EventSortOrder) {
        self.event_sort = sort;
        self.sort_events();
    }

    /// サイドバーの完了トグル。選択中イベントならメモリ上の編集中ドキュメントを更新（呼び出し側で自動保存）、
    /// 非選択イベントならディスク上で安全に更新して一覧を再読込する。
    pub fn toggle_event_completed(&mut self, index: usize) -> Result<bool> {
        if self.selected_event_index == Some(index)
            && let Some(loaded) = self.current_event.as_mut()
        {
            let next = !loaded
                .document
                .event()
                .get("completed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            loaded.document.event_mut().set("completed", next);
            if let Some(item) = self.events.get_mut(index) {
                item.completed = next;
            }
            self.dirty = true;
            return Ok(next);
        }
        let item = self
            .events
            .get(index)
            .context("対象のイベントが見つかりません")?
            .clone();
        let store = EventStore::new(self.root.events_dir());
        let mut loaded = store
            .load(&item.entry)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let next = !loaded
            .document
            .event()
            .get("completed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        loaded.document.event_mut().set("completed", next);
        let backups = self.root.generation_backups_dir();
        let options = SaveOptions {
            expected: ExpectedBase {
                sha256: Some(loaded.sha256.clone()),
                ..Default::default()
            },
            backup: Some(GenerationPolicy::new(&backups, 5)),
            style: Some(loaded.style),
        };
        save_event(&loaded.entry.json_path, &loaded.document, &options)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.reload_events();
        Ok(next)
    }

    /// サイドバーのインライン編集（名前・開催日・会場）。
    pub fn update_event_inline(
        &mut self,
        index: usize,
        name: &str,
        date: &str,
        venue: &str,
    ) -> Result<()> {
        let trimmed_name = name.trim();
        ensure!(!trimmed_name.is_empty(), "イベント名を入力してください");
        if self.selected_event_index == Some(index)
            && let Some(loaded) = self.current_event.as_mut()
        {
            let ev = loaded.document.event_mut();
            ev.set("name", trimmed_name);
            ev.set("date", date.trim());
            ev.set("venue", venue.trim());
            if let Some(item) = self.events.get_mut(index) {
                item.name = trimmed_name.to_string();
                item.date = date.trim().to_string();
                item.venue = venue.trim().to_string();
            }
            self.dirty = true;
            return Ok(());
        }
        let item = self
            .events
            .get(index)
            .context("対象のイベントが見つかりません")?
            .clone();
        let store = EventStore::new(self.root.events_dir());
        let mut loaded = store
            .load(&item.entry)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let ev = loaded.document.event_mut();
        ev.set("name", trimmed_name);
        ev.set("date", date.trim());
        ev.set("venue", venue.trim());
        let backups = self.root.generation_backups_dir();
        let options = SaveOptions {
            expected: ExpectedBase {
                sha256: Some(loaded.sha256.clone()),
                ..Default::default()
            },
            backup: Some(GenerationPolicy::new(&backups, 5)),
            style: Some(loaded.style),
        };
        save_event(&loaded.entry.json_path, &loaded.document, &options)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.reload_events();
        Ok(())
    }

    pub fn select_event(&mut self, index: usize) -> Result<()> {
        ensure!(
            !self.dirty,
            "未保存の変更があります。イベントを選び直す前に変更を保存してください"
        );
        self.load_event(index)
    }

    /// 画面で破棄を確認した場合に限り、編集中のイベントをディスクから読み直す。
    pub(crate) fn reload_from_disk(&mut self) -> Result<()> {
        self.reload_all();
        if let Some(index) = self.selected_event_index {
            self.load_event(index)?;
        } else {
            ensure!(
                self.current_event.is_none(),
                "編集中のイベントがディスクに見つかりません"
            );
        }
        Ok(())
    }

    fn load_event(&mut self, index: usize) -> Result<()> {
        let item = self
            .events
            .get(index)
            .context("選択されたイベントが見つかりません")?
            .clone();
        let store = EventStore::new(self.root.events_dir());
        let loaded = store
            .load(&item.entry)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.map_slots = discover_maps(&loaded.entry.dir, &loaded.document);
        self.active_map_index = 0;
        self.map_zoom = 1.0;
        self.map_pan_x = 0.0;
        self.map_pan_y = 0.0;
        self.map_hovered_pin = None;
        self.map_dragging_pin = None;
        self.map_pin_add_modal = None;
        self.map_circle_filter = MapCircleFilter::Unplaced;
        self.selected_circle_index = (!loaded.document.circles().is_empty()).then_some(0);
        self.expanded_circle_index = None;
        self.selected_item_index = None;
        self.context_menu = None;
        self.priority_dropdown = None;
        // 同じイベントの再読込では、画面で切り替えた収集オプションを保つ。
        let event_changed = self
            .current_event
            .as_ref()
            .is_none_or(|previous| previous.entry.dir_name != loaded.entry.dir_name);
        self.current_event = Some(loaded);
        self.selected_event_index = Some(index);
        self.dirty = false;
        self.confirm_delete_event = false;
        self.confirm_delete_circle = false;
        if event_changed {
            self.reset_crawl_options();
        }
        Ok(())
    }

    pub fn select_event_by_dir(&mut self, dir_name: &str) -> Result<()> {
        let idx = self
            .events
            .iter()
            .position(|e| e.entry.dir_name == dir_name)
            .context("指定イベントが見つかりません")?;
        self.select_event(idx)
    }

    /// 閉じる操作でも通常の競合検査を行い、保存できなければ編集を残す。
    pub fn prepare_to_close(&mut self) -> bool {
        if !self.dirty {
            return true;
        }
        match self.save_current_event() {
            Ok(_) if !self.dirty => return true,
            Ok(_) => self.set_error("保存対象が見つからないため終了できません"),
            Err(error) => self.set_error(format!("変更を保存できないため終了できません: {error}")),
        }
        false
    }

    pub fn save_current_event(&mut self) -> Result<bool> {
        let Some(loaded) = self.current_event.as_mut() else {
            return Ok(false);
        };
        let backups = self.root.generation_backups_dir();
        let options = SaveOptions {
            expected: ExpectedBase {
                sha256: Some(loaded.sha256.clone()),
                ..Default::default()
            },
            backup: Some(GenerationPolicy::new(&backups, 5)),
            style: Some(loaded.style),
        };
        let receipt = save_event(&loaded.entry.json_path, &loaded.document, &options)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        loaded.fingerprint = receipt.fingerprint;
        loaded.sha256 = receipt.sha256;
        self.dirty = false;
        self.reload_events();
        Ok(receipt.written)
    }

    pub fn create_new_event(
        &mut self,
        name: &str,
        date: &str,
        venue: &str,
        url: &str,
    ) -> Result<String> {
        ensure!(
            !self.dirty,
            "未保存の変更があります。新しいイベントを作成する前に保存してください"
        );
        let trimmed_name = name.trim();
        ensure!(!trimmed_name.is_empty(), "イベント名を入力してください");
        let events_dir = self.root.events_dir();
        fs::create_dir_all(&events_dir)?;

        let safe_name: String = trimmed_name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || matches!(c, '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let date_slug: String = date.chars().filter(|c| c.is_ascii_digit()).collect();
        let base_dir = if date_slug.is_empty() {
            safe_name
        } else {
            format!("{safe_name}_{date_slug}")
        };
        let mut dir_name = base_dir.clone();
        let mut suffix = 2usize;
        while events_dir.join(&dir_name).exists() {
            dir_name = format!("{base_dir}_{suffix}");
            suffix += 1;
        }

        let dir_path = events_dir.join(&dir_name);
        fs::create_dir_all(&dir_path)?;

        let mut ev_rec = Record::new();
        ev_rec.set("name", trimmed_name);
        ev_rec.set("date", date.trim());
        ev_rec.set("venue", venue.trim());
        ev_rec.set("event_url", url.trim());
        ev_rec.set("url", url.trim());
        ev_rec.set("memo", "");
        ev_rec.set("maps", Value::Array(Vec::new()));
        ev_rec.set("completed", false);
        ev_rec.set("created_at", chrono::Local::now().to_rfc3339());

        let mut doc = EventDocument::new(ev_rec);
        let uid = format!(
            "ev_{}",
            &sha256_hex(
                format!(
                    "{dir_name}:{}",
                    chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
                )
                .as_bytes()
            )[..16]
        );
        doc.extra_mut().set("event_uid", uid);

        let json_path = dir_path.join("event.json");
        save_event(
            &json_path,
            &doc,
            &SaveOptions {
                style: Some(JsonStyle::EVENT),
                ..Default::default()
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;

        self.reload_events();
        self.select_event_by_dir(&dir_name)?;
        Ok(dir_name)
    }

    pub fn update_current_event_meta(
        &mut self,
        name: &str,
        date: &str,
        venue: &str,
        url: &str,
        memo: &str,
        completed: bool,
    ) -> Result<()> {
        let loaded = self
            .current_event
            .as_mut()
            .context("イベントが選択されていません")?;
        let ev = loaded.document.event_mut();
        ev.set("name", name.trim());
        ev.set("date", date.trim());
        ev.set("venue", venue.trim());
        ev.set("event_url", url.trim());
        ev.set("url", url.trim());
        ev.set("memo", memo);
        ev.set("completed", completed);
        self.dirty = true;
        Ok(())
    }

    pub fn delete_current_event(&mut self) -> Result<String> {
        ensure!(
            !self.dirty,
            "未保存の変更があります。イベントを削除する前に保存してください"
        );
        let loaded = self
            .current_event
            .as_ref()
            .context("削除対象のイベントが選択されていません")?;
        let dir_name = loaded.entry.dir_name.clone();
        // 安全のためバックアップへ退避してから元ディレクトリを削除する。
        let trash_base = self.root.generation_backups_dir().join("deleted_events");
        fs::create_dir_all(&trash_base)?;
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
        let archived = trash_base.join(format!("{dir_name}_{stamp}"));
        fs::rename(&loaded.entry.dir, &archived)?;

        self.current_event = None;
        self.selected_event_index = None;
        self.selected_circle_index = None;
        self.selected_item_index = None;
        self.map_slots.clear();
        self.dirty = false;
        self.confirm_delete_event = false;
        self.reload_events();
        if !self.events.is_empty() {
            let _ = self.select_event(0);
        }
        Ok(dir_name)
    }

    /// 検索文字列とステータスフィルタに基づくサークル添字一覧を返す。
    pub fn filtered_circle_indices(&self, query: &str) -> Vec<usize> {
        let Some(loaded) = &self.current_event else {
            return Vec::new();
        };
        let norm_query = normalize_search_text(query);
        let raw_lower = query.trim().to_ascii_lowercase();
        let all_priority = self.priority_filters.iter().all(|&b| b);
        let all_check = self.check_filters.iter().all(|&b| b);
        let genre_filter = self
            .genre_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut out = Vec::with_capacity(loaded.document.circles().len());

        for (idx, circle) in loaded.document.circles().iter().enumerate() {
            let matches_filter = match self.circle_filter {
                CircleFilter::All => true,
                CircleFilter::NotYet => circle.status() == PurchaseStatus::NotYet,
                CircleFilter::Bought => circle.status() == PurchaseStatus::Bought,
                CircleFilter::CouldntBuy => circle.status() == PurchaseStatus::CouldntBuy,
                CircleFilter::Skipped => circle.status() == PurchaseStatus::Skipped,
                CircleFilter::Unpinned => circle.pin().is_none(),
                CircleFilter::Absent => circle.is_absent(),
                CircleFilter::NeedsRecheck => circle.text("catalog_status") == "needs_recheck",
            };
            if !matches_filter {
                continue;
            }
            if !all_check {
                let slot = match circle.status() {
                    PurchaseStatus::NotYet => 0,
                    PurchaseStatus::Bought => 1,
                    PurchaseStatus::CouldntBuy => 2,
                    PurchaseStatus::Skipped => 3,
                };
                if !self.check_filters[slot] {
                    continue;
                }
            }
            if !all_priority {
                let p = circle
                    .get("priority_color")
                    .and_then(Value::as_i64)
                    .unwrap_or(5);
                let slot = match p {
                    11 => 1,
                    10 => 2,
                    15 => 3,
                    _ => 0,
                };
                if !self.priority_filters[slot] {
                    continue;
                }
            }
            match self.catalog_filter {
                CatalogFilter::All => {}
                CatalogFilter::WithPost | CatalogFilter::WithoutPost => {
                    if CatalogFilter::has_post(circle)
                        != (self.catalog_filter == CatalogFilter::WithPost)
                    {
                        continue;
                    }
                }
                CatalogFilter::Confirmed | CatalogFilter::Preview => {
                    let status = if self.catalog_filter == CatalogFilter::Confirmed {
                        "confirmed"
                    } else {
                        "preview"
                    };
                    if circle.text("catalog_status").trim() != status {
                        continue;
                    }
                }
                CatalogFilter::HasCut => {
                    if circle.text("circle_cut_filename").is_empty() {
                        continue;
                    }
                }
                CatalogFilter::NoCut => {
                    if !circle.text("circle_cut_filename").is_empty() {
                        continue;
                    }
                }
                CatalogFilter::NeedsRecheck => {
                    if circle.text("catalog_status") != "needs_recheck" {
                        continue;
                    }
                }
            }
            if let Some(target_genre) = genre_filter {
                let g = self.display_genre(circle);
                if g.trim() != target_genre {
                    continue;
                }
            }
            if !norm_query.is_empty() || !raw_lower.is_empty() {
                let mut matched = false;
                let haystacks = [
                    circle.name(),
                    circle.penname(),
                    circle.space(),
                    circle.hall(),
                    circle.text("memo"),
                    circle.text("twitter_url"),
                ];
                for text in haystacks {
                    if (!norm_query.is_empty() && normalize_search_text(text).contains(&norm_query))
                        || (!raw_lower.is_empty() && text.to_ascii_lowercase().contains(&raw_lower))
                    {
                        matched = true;
                        break;
                    }
                }
                if !matched {
                    for item in circle.items() {
                        let name = item.name();
                        if (!norm_query.is_empty()
                            && normalize_search_text(name).contains(&norm_query))
                            || (!raw_lower.is_empty()
                                && name.to_ascii_lowercase().contains(&raw_lower))
                        {
                            matched = true;
                            break;
                        }
                    }
                }
                if !matched {
                    continue;
                }
            }
            out.push(idx);
        }
        if self.favorite_sort {
            out.sort_by_key(|&idx| {
                let fav = loaded
                    .document
                    .circles()
                    .get(idx)
                    .is_some_and(|c| self.circle_master_flags(c.name(), c.penname()).0);
                (!fav, idx)
            });
        }
        out
    }

    /// 購入状態フィルタの「見送り以外」ショートカット。すでに「見送り以外」なら全選択へ戻す。
    pub fn set_check_filters_except_skipped(&mut self) {
        if self.check_filters == [true, true, true, false] {
            self.check_filters = [true; 4];
        } else {
            self.check_filters = [true, true, true, false];
        }
    }

    pub fn budget_summary(&self) -> BudgetSummary {
        let Some(loaded) = &self.current_event else {
            return BudgetSummary::default();
        };
        let mut summary = BudgetSummary::default();
        for circle in loaded.document.circles() {
            for item in circle.items() {
                summary.total_items += 1;
                let price = item.price().unwrap_or(0).max(0);
                match circle.item_status(&item) {
                    PurchaseStatus::NotYet => {
                        summary.planned_yen += price;
                        summary.remaining_yen += price;
                    }
                    PurchaseStatus::Bought => {
                        summary.planned_yen += price;
                        summary.bought_yen += price;
                    }
                    PurchaseStatus::CouldntBuy | PurchaseStatus::Skipped => {}
                }
            }
        }
        summary
    }

    pub fn selected_circle(&self) -> Option<&Circle> {
        let idx = self.selected_circle_index?;
        self.current_event.as_ref()?.document.circles().get(idx)
    }

    /// 選択中のサークルの頒布物のうち、他のイベントで買った記録があるものの添字。
    /// 現在のイベントの記録は含めない（このイベントの購入状態は行の状態で見る）。
    pub fn known_purchased_items(&self, circle_index: usize) -> HashSet<usize> {
        let Some(loaded) = &self.current_event else {
            return HashSet::new();
        };
        let Some(circle) = loaded.document.circles().get(circle_index) else {
            return HashSet::new();
        };
        let mut known = HashSet::new();
        for item in circle.items() {
            let seen = self
                .purchase_index
                .iter()
                .filter(|(dir_name, _)| **dir_name != loaded.entry.dir_name)
                .any(|(_, index)| is_known_purchased(index, circle, &item));
            if seen {
                known.insert(item.index);
            }
        }
        known
    }

    pub fn cycle_circle_status(&mut self, index: usize) -> Option<PurchaseStatus> {
        let circle = self
            .current_event
            .as_mut()?
            .document
            .circles_mut()
            .get_mut(index)?;
        let next = circle.status().next();
        circle.set_status(next);
        self.dirty = true;
        Some(next)
    }

    pub fn set_circle_status(&mut self, index: usize, status: PurchaseStatus) -> bool {
        let Some(circle) = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(index))
        else {
            return false;
        };
        circle.set_status(status);
        self.dirty = true;
        true
    }

    /// サークルの購入状態を変更し、配下の全頒布物の購入状態も同じ状態へ連動させる。
    pub fn set_circle_status_with_items(&mut self, index: usize, status: PurchaseStatus) -> bool {
        let Some(circle) = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(index))
        else {
            return false;
        };
        circle.set_status(status);
        let item_count = circle.item_count();
        for item_idx in 0..item_count {
            let _ = circle.set_item_status(item_idx, status);
        }
        self.dirty = true;
        true
    }

    /// サークルの購入状態を次へ進め、配下の全頒布物も連動させる。
    pub fn cycle_circle_status_with_items(&mut self, index: usize) -> Option<PurchaseStatus> {
        let next = self
            .current_event
            .as_ref()?
            .document
            .circles()
            .get(index)?
            .status()
            .next();
        self.set_circle_status_with_items(index, next)
            .then_some(next)
    }

    /// サークルの「要再確認」フラグ（`catalog_status = "needs_recheck"`）をトグルする。
    pub fn mark_circle_needs_recheck(&mut self, idx: usize) -> Result<bool> {
        let circle = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(idx))
            .context("サークルが見つかりません")?;
        let next = circle.text("catalog_status") != "needs_recheck";
        if next {
            circle.set("catalog_status", "needs_recheck");
        } else {
            circle.set("catalog_status", "");
        }
        self.dirty = true;
        Ok(next)
    }

    /// 指定行の直後に空サークルを 1 件挿入する。
    pub fn insert_circle_after(&mut self, idx: usize) -> Result<usize> {
        let loaded = self
            .current_event
            .as_mut()
            .context("イベントが選択されていません")?;
        let insert_at = (idx + 1).min(loaded.document.circles().len());
        let mut rec = Record::new();
        rec.set("name", "");
        rec.set("penname", "");
        rec.set("space", "");
        rec.set("hall", "");
        rec.set("twitter_url", "");
        rec.set("website_url", "");
        rec.set("memo", "");
        rec.set("priority_color", 5_i64);
        rec.set("checked", 0_i64);
        rec.set("items", Value::Array(Vec::new()));
        rec.set("item_images", Value::Array(Vec::new()));
        loaded
            .document
            .circles_mut()
            .insert(insert_at, Circle::from(rec));
        self.selected_circle_index = Some(insert_at);
        if let Some(exp) = self.expanded_circle_index
            && exp >= insert_at
        {
            self.expanded_circle_index = Some(exp + 1);
        }
        self.selected_item_index = None;
        self.dirty = true;
        Ok(insert_at)
    }

    pub fn toggle_circle_absent(&mut self, index: usize) -> Option<bool> {
        let circle = self
            .current_event
            .as_mut()?
            .document
            .circles_mut()
            .get_mut(index)?;
        let next = !circle.is_absent();
        circle.set_absent(next);
        self.dirty = true;
        Some(next)
    }

    /// 優先度を設定する。値は `event.json` と Android が使う 4 値（低 5・中 11・高 10・最優先 15）だけで、
    /// それ以外（旧画面の 1〜10 の連続値など）は受け付けない。
    pub fn set_circle_priority(&mut self, index: usize, priority: i64) -> bool {
        if priority_option(priority).is_none() {
            return false;
        }
        let Some(circle) = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(index))
        else {
            return false;
        };
        circle.set("priority_color", priority);
        self.dirty = true;
        true
    }

    /// 優先度色を未設定に戻す。
    pub fn clear_circle_priority(&mut self, index: usize) -> bool {
        let Some(circle) = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(index))
        else {
            return false;
        };
        circle.remove("priority_color");
        self.dirty = true;
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_circle_fields(
        &mut self,
        index: usize,
        name: &str,
        penname: &str,
        space: &str,
        hall: &str,
        twitter_url: &str,
        website_url: &str,
        memo: &str,
    ) -> Result<()> {
        let circle = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(index))
            .context("サークルが見つかりません")?;
        circle.set("name", name.trim());
        circle.set("penname", penname.trim());
        circle.set("space", space.trim());
        circle.set("hall", hall.trim());
        circle.set("twitter_url", twitter_url.trim());
        circle.set("website_url", website_url.trim());
        circle.set("memo", memo);
        self.dirty = true;
        Ok(())
    }

    pub fn add_circle(&mut self, name: &str, penname: &str, space: &str) -> Result<usize> {
        let trimmed = name.trim();
        ensure!(!trimmed.is_empty(), "サークル名を入力してください");
        let loaded = self
            .current_event
            .as_mut()
            .context("イベントが選択されていません")?;
        let mut rec = Record::new();
        rec.set("name", trimmed);
        rec.set("penname", penname.trim());
        rec.set("space", space.trim());
        rec.set("hall", "");
        rec.set("twitter_url", "");
        rec.set("website_url", "");
        rec.set("memo", "");
        rec.set("priority_color", 5_i64);
        rec.set("checked", 0_i64);
        rec.set("items", Value::Array(Vec::new()));
        rec.set("item_images", Value::Array(Vec::new()));
        loaded.document.circles_mut().push(Circle::from(rec));
        let idx = loaded.document.circles().len() - 1;
        self.selected_circle_index = Some(idx);
        self.selected_item_index = None;
        self.dirty = true;
        Ok(idx)
    }

    pub fn delete_circle(&mut self, index: usize) -> Result<String> {
        let loaded = self
            .current_event
            .as_mut()
            .context("イベントが選択されていません")?;
        ensure!(
            index < loaded.document.circles().len(),
            "範囲外のサークルです"
        );
        let removed = loaded.document.circles_mut().remove(index);
        let name = removed.name().to_string();
        let len = loaded.document.circles().len();
        self.selected_circle_index = if len == 0 {
            None
        } else {
            Some(index.min(len - 1))
        };
        self.selected_item_index = None;
        self.dirty = true;
        self.confirm_delete_circle = false;
        Ok(name)
    }

    pub fn cycle_item_status(
        &mut self,
        circle_idx: usize,
        item_idx: usize,
    ) -> Result<PurchaseStatus> {
        let circle = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(circle_idx))
            .context("サークルが見つかりません")?;
        let current = circle
            .items()
            .nth(item_idx)
            .map(|it| circle.item_status(&it))
            .context("頒布物が見つかりません")?;
        let next = current.next();
        circle
            .set_item_status(item_idx, next)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.dirty = true;
        Ok(next)
    }

    pub fn add_item(
        &mut self,
        circle_idx: usize,
        name: &str,
        price_str: &str,
        item_type: &str,
    ) -> Result<()> {
        let trimmed = name.trim();
        ensure!(!trimmed.is_empty(), "頒布物名を入力してください");
        let price = if price_str.trim().is_empty() {
            0_i64
        } else {
            price_str
                .trim()
                .parse::<i64>()
                .context("価格は整数で入力してください")?
        };
        let circle = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(circle_idx))
            .context("サークルが見つかりません")?;
        let mut items = circle.array("items").cloned().unwrap_or_default();
        let mut obj = Map::new();
        obj.insert("name".into(), Value::String(trimmed.to_string()));
        obj.insert("price".into(), Value::from(price));
        obj.insert("type".into(), Value::String(item_type.trim().to_string()));
        obj.insert("description".into(), Value::String(String::new()));
        obj.insert("checked".into(), Value::from(0_i64));
        items.push(Value::Object(obj));
        circle.set("items", Value::Array(items));
        self.dirty = true;
        Ok(())
    }

    pub fn delete_item(&mut self, circle_idx: usize, item_idx: usize) -> Result<()> {
        let circle = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(circle_idx))
            .context("サークルが見つかりません")?;
        let mut items = circle.array("items").cloned().unwrap_or_default();
        ensure!(item_idx < items.len(), "頒布物が見つかりません");
        items.remove(item_idx);
        circle.set("items", Value::Array(items));
        self.selected_item_index = match self.selected_item_index {
            Some(selected) if selected == item_idx => None,
            Some(selected) if selected > item_idx => Some(selected - 1),
            other => other,
        };
        self.dirty = true;
        Ok(())
    }

    /// 頒布物の名前・価格・種別・メモを反映する。1 つでも不正なら何も変えない。
    /// 購入状態・画像・未知のキーは変わらない。
    pub fn update_item(
        &mut self,
        circle_idx: usize,
        item_idx: usize,
        name: &str,
        price: &str,
        item_type: &str,
        description: &str,
    ) -> Result<()> {
        let circle = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(circle_idx))
            .context("サークルが見つかりません")?;
        let mut edited = circle.clone();
        for (field, text) in [
            (ItemField::Name, name),
            (ItemField::Price, price),
            (ItemField::Type, item_type),
            (ItemField::Description, description),
        ] {
            edited
                .set_item_field(item_idx, field, text)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        if edited != *circle {
            *circle = edited;
            self.dirty = true;
        }
        Ok(())
    }

    /// 頒布物を 1 つ上げる/下げる。編集対象は動かした頒布物に付いていく。
    pub fn move_item(&mut self, circle_idx: usize, item_idx: usize, up: bool) -> Result<()> {
        let circle = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(circle_idx))
            .context("サークルが見つかりません")?;
        let count = circle.item_count();
        let target = if up {
            item_idx.checked_sub(1)
        } else {
            Some(item_idx + 1).filter(|next| *next < count)
        };
        // 端で動かせない時は、何もしない（エラーにもしない）。
        let Some(target) = target else {
            return Ok(());
        };
        circle
            .move_item(item_idx, target)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        if self.selected_item_index == Some(item_idx) {
            self.selected_item_index = Some(target);
        } else if self.selected_item_index == Some(target) {
            self.selected_item_index = Some(item_idx);
        }
        self.dirty = true;
        Ok(())
    }

    pub fn register_selected_default_cut(&mut self) -> Result<bool> {
        let loaded = self
            .current_event
            .as_ref()
            .context("イベントが選択されていません")?;
        let idx = self
            .selected_circle_index
            .context("サークルが選択されていません")?;
        let circle = loaded
            .document
            .circles()
            .get(idx)
            .context("サークルが見つかりません")?;
        let cut_rel = circle.text("circle_cut_filename");
        ensure!(
            !cut_rel.is_empty(),
            "サークルカット画像が設定されていません"
        );
        let img_path = loaded.entry.dir.join(cut_rel);
        ensure!(
            img_path.is_file(),
            "サークルカット画像ファイルが見つかりません"
        );

        let cm_store =
            CircleMasterStore::new(self.root.circle_master_json(), self.root.default_cuts_dir());
        let mut loaded_cm = cm_store.load().map_err(|e| anyhow::anyhow!("{e}"))?;
        let backup = GenerationPolicy::new(self.root.generation_backups_dir(), 5);
        let registered = cm_store
            .register_default_cut(
                &mut loaded_cm.master,
                loaded_cm.style,
                &CutRegistration {
                    circle_name: circle.name(),
                    penname: circle.penname(),
                    image_path: &img_path,
                    kind: CUT_KIND_DEFAULT,
                },
                Some(&backup),
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.reload_circle_master_stats();
        Ok(registered)
    }

    /// 選択中サークルの画像一覧（サークルカット + 頒布物画像）を収集する。
    pub fn circle_images(&self, circle_idx: usize) -> Vec<ViewerImage> {
        let Some(loaded) = &self.current_event else {
            return Vec::new();
        };
        let Some(circle) = loaded.document.circles().get(circle_idx) else {
            return Vec::new();
        };
        let mut images = Vec::new();
        let mut seen = HashSet::new();

        let cut = circle.text("circle_cut_filename");
        if !cut.is_empty() {
            let p = loaded.entry.dir.join(cut);
            if p.is_file() && seen.insert(p.clone()) {
                images.push(ViewerImage {
                    label: format!("サークルカット ({cut})"),
                    path: p,
                });
            }
        }
        if let Some(arr) = circle.array("item_images") {
            for (i, val) in arr.iter().enumerate() {
                let rel = match val {
                    Value::String(s) => s.as_str(),
                    Value::Object(obj) => obj.get("path").and_then(Value::as_str).unwrap_or(""),
                    _ => "",
                };
                if !rel.is_empty() {
                    let p = loaded.entry.dir.join(rel);
                    if p.is_file() && seen.insert(p.clone()) {
                        images.push(ViewerImage {
                            label: format!("おしながき画像 #{}", i + 1),
                            path: p,
                        });
                    }
                }
            }
        }
        for item in circle.items() {
            if let Some(rel) = item.raw().get("image").and_then(Value::as_str)
                && !rel.is_empty()
            {
                let p = loaded.entry.dir.join(rel);
                if p.is_file() && seen.insert(p.clone()) {
                    images.push(ViewerImage {
                        label: format!("頒布物: {}", item.name()),
                        path: p,
                    });
                }
            }
        }
        images
    }

    pub fn circle_cut_path(&self, circle_idx: usize) -> Option<PathBuf> {
        let loaded = self.current_event.as_ref()?;
        let circle = loaded.document.circles().get(circle_idx)?;
        let cut = circle.text("circle_cut_filename");
        if cut.is_empty() {
            return None;
        }
        let path = loaded.entry.dir.join(cut);
        path.is_file().then_some(path)
    }

    // ---- マップ・ピン操作 ----

    pub fn active_map(&self) -> Option<&MapSlot> {
        self.map_slots.get(self.active_map_index)
    }

    pub fn place_pin_for_selected(&mut self, x: f64, y: f64) -> Result<()> {
        let map_number = self.active_map().map_or(1, |m| m.map_number);
        let pin = Pin::new(x, y).map_err(|e| anyhow::anyhow!("{e}"))?;
        let idx = self
            .selected_circle_index
            .context("先にサークルを選択してください")?;
        let circle = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(idx))
            .context("サークルが見つかりません")?;
        circle.set_pin(pin);
        circle.set("map_number", map_number);
        self.dirty = true;
        Ok(())
    }

    pub fn add_calibration_for_selected(&mut self, x: f64, y: f64) -> Result<()> {
        let map_number = self.active_map().map_or(1, |m| m.map_number);
        let pin = Pin::new(x, y).map_err(|e| anyhow::anyhow!("{e}"))?;
        let idx = self
            .selected_circle_index
            .context("先にサークルを選択してください")?;
        let loaded = self
            .current_event
            .as_mut()
            .context("イベントが選択されていません")?;
        let circle = loaded
            .document
            .circles()
            .get(idx)
            .context("サークルが見つかりません")?;
        let point = CalibrationPoint {
            space: circle.space().to_string(),
            circle_name: circle.name().to_string(),
            map_number,
            pin,
        };
        upsert_calibration_point(loaded.document.event_mut(), &point);
        self.dirty = true;
        Ok(())
    }

    pub fn clear_pin_for_selected(&mut self) -> Result<()> {
        let idx = self
            .selected_circle_index
            .context("サークルが選択されていません")?;
        self.clear_pin_for_circle(idx)
    }

    pub fn place_pin_for_circle(&mut self, idx: usize, x: f64, y: f64) -> Result<()> {
        let map_number = self.active_map().map_or(1, |m| m.map_number);
        let pin = Pin::new(x, y).map_err(|e| anyhow::anyhow!("{e}"))?;
        let circle = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(idx))
            .context("サークルが見つかりません")?;
        circle.set_pin(pin);
        circle.set("map_number", map_number);
        self.dirty = true;
        Ok(())
    }

    pub fn clear_pin_for_circle(&mut self, idx: usize) -> Result<()> {
        let circle = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(idx))
            .context("サークルが見つかりません")?;
        circle.clear_pin();
        self.dirty = true;
        Ok(())
    }

    /// 既存ピンの座標から、そのまま校正点を追加（同一スペース・同一マップなら上書き）する。
    pub fn add_calibration_from_pin(&mut self, idx: usize) -> Result<(String, f64, f64)> {
        let fallback_map = self.active_map().map_or(1, |m| m.map_number);
        let loaded = self
            .current_event
            .as_mut()
            .context("イベントが選択されていません")?;
        let circle = loaded
            .document
            .circles()
            .get(idx)
            .context("サークルが見つかりません")?;
        let pin = circle
            .pin()
            .context("校正点に追加するには、先にこのサークルのピンを配置してください")?;
        let space = circle.space().trim().to_string();
        let circle_name = circle.name().trim().to_string();
        let map_number = circle.map_number().unwrap_or(fallback_map);
        let point = CalibrationPoint {
            space: space.clone(),
            circle_name,
            map_number,
            pin,
        };
        upsert_calibration_point(loaded.document.event_mut(), &point);
        self.dirty = true;
        Ok((space, pin.x, pin.y))
    }

    /// 校正点（`event.map_calibration_points[index]`）を削除する。
    pub fn remove_calibration_point(&mut self, index: usize) -> Result<bool> {
        let loaded = self
            .current_event
            .as_mut()
            .context("イベントが選択されていません")?;
        let mut points = loaded
            .document
            .event()
            .array("map_calibration_points")
            .cloned()
            .unwrap_or_default();
        if index >= points.len() {
            return Ok(false);
        }
        points.remove(index);
        loaded
            .document
            .event_mut()
            .set("map_calibration_points", Value::Array(points));
        self.dirty = true;
        Ok(true)
    }

    /// マップを前後へ切り替える（`delta`: -1 で前、+1 で次）。切り替わったら `true`。
    pub fn switch_map_by_offset(&mut self, delta: isize) -> bool {
        let len = self.map_slots.len();
        if len <= 1 || delta == 0 {
            return false;
        }
        let len_isize = isize::try_from(len).unwrap_or(1);
        let current = isize::try_from(self.active_map_index).unwrap_or(0);
        let next = (current + delta).rem_euclid(len_isize);
        let next_idx = usize::try_from(next).unwrap_or(0);
        if next_idx == self.active_map_index {
            return false;
        }
        self.active_map_index = next_idx;
        self.map_hovered_pin = None;
        self.map_dragging_pin = None;
        self.map_pin_add_modal = None;
        true
    }

    pub fn find_nearest_pin(&self, x: f64, y: f64, max_dist: f64) -> Option<usize> {
        let loaded = self.current_event.as_ref()?;
        let map_number = self.active_map().map_or(1, |m| m.map_number);
        let mut best: Option<(usize, f64)> = None;
        for (idx, circle) in loaded.document.circles().iter().enumerate() {
            let c_map = circle.map_number().unwrap_or(1);
            if c_map != map_number {
                continue;
            }
            if let Some(pin) = circle.pin() {
                let d = ((pin.x - x).powi(2) + (pin.y - y).powi(2)).sqrt();
                if d <= max_dist && best.is_none_or(|(_, bd)| d < bd) {
                    best = Some((idx, d));
                }
            }
        }
        best.map(|(idx, _)| idx)
    }

    // ---- 過去出展検索 ----

    pub fn run_history_search(&mut self, query: &str) {
        let today_dt = chrono::Local::now().date_naive();
        let today = Ymd::new(today_dt.year(), today_dt.month(), today_dt.day()).unwrap_or(Ymd {
            year: 2026,
            month: 12,
            day: 14,
        });
        let store = EventStore::new(self.root.events_dir());
        match store.search_history(query, 200, today) {
            Ok(resp) => {
                self.history_result = Some(resp);
                self.history_error = None;
            }
            Err(e) => {
                self.history_result = None;
                self.history_error = Some(e.to_string());
            }
        }
    }

    // ---- 永続キュー・ワーカー・X URL 再処理 ----

    fn open_queue(&self) -> Result<Queue> {
        if let Some(parent) = self.queue_path.parent() {
            fs::create_dir_all(parent)?;
        }
        Queue::open(&self.queue_path)
    }

    pub fn refresh_queue(&mut self) {
        if let Ok(q) = self.open_queue() {
            if let Ok(jobs) = q.job_details() {
                self.queue_jobs = jobs;
            }
            if let Ok(logs) = q.logs(self.selected_job_id) {
                self.queue_logs = logs;
            }
        }
        self.reprocess_history = reprocess_log::read(&self.root).unwrap_or_default();
    }

    /// 画面に出す再処理履歴（記録順の末尾 `limit` 件）。状態と 1 行の表示。
    pub fn reprocess_history_lines(&self, limit: usize) -> Vec<(ReprocessState, String)> {
        let skip = self.reprocess_history.len().saturating_sub(limit);
        self.reprocess_history
            .iter()
            .skip(skip)
            .map(|entry| {
                let time = chrono::DateTime::from_timestamp(entry.at, 0)
                    .map(|utc| {
                        utc.with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M:%S")
                            .to_string()
                    })
                    .unwrap_or_default();
                (entry.record.state, entry.display(&time))
            })
            .collect()
    }

    pub fn enqueue_job(&mut self, kind: Kind, payload: Value, attempts: u8) -> Result<i64> {
        let q = self.open_queue()?;
        let id = q.enqueue(&Job { kind, payload }, attempts)?;
        self.selected_job_id = Some(id);
        self.refresh_queue();
        Ok(id)
    }

    // ---- 巡回・解析（run_main_pipeline / validate_crawl / extract_twitter_catalogs） ----

    pub(crate) fn config_value(&self) -> Option<Value> {
        ConfigStore::new(self.root.config_yaml()).load_value().ok()
    }

    /// 現在のイベントの保存済み `crawl_settings`（`event` オブジェクト内）。
    fn event_crawl_settings(&self) -> Option<Value> {
        self.current_event
            .as_ref()
            .and_then(|loaded| loaded.document.event().get("crawl_settings").cloned())
    }

    /// 収集オプションを「既定値 → config.yaml → イベントの保存値」から読み直す。
    pub fn reset_crawl_options(&mut self) {
        let config = self.config_value();
        let event = self.event_crawl_settings();
        self.crawl_options = CrawlOptions::resolve(config.as_ref(), event.as_ref());
        // 旧デスクトップ版の初期値。明示された無効設定を優先する。
        if [config.as_ref(), event.as_ref()]
            .into_iter()
            .flatten()
            .all(|layer| layer.get("use_grok_search").is_none())
        {
            self.crawl_options.use_grok_search = true;
        }
    }

    /// 巡回・解析の入力欄へ入れる既定値。選択中のイベントのフォルダ・開催日・URL から作る。
    pub fn crawl_defaults(&self) -> CrawlDefaults {
        let config = self.config_value();
        let event_settings = self.event_crawl_settings();
        let days = |key: &str, fallback: u32| -> String {
            [event_settings.as_ref(), config.as_ref()]
                .into_iter()
                .flatten()
                .find_map(|layer| layer.get(key).and_then(Value::as_u64))
                .map_or_else(|| fallback.to_string(), |days| days.to_string())
        };
        let (urls, output_dir, event_date) = match &self.current_event {
            Some(loaded) => (
                event_source_urls(&loaded.document.event().to_value()).join(" "),
                loaded.entry.dir.to_string_lossy().replace('\\', "/"),
                loaded.document.event_date().to_string(),
            ),
            None => (String::new(), String::new(), String::new()),
        };
        CrawlDefaults {
            urls,
            output_dir,
            event_date,
            days_before: days("days_before", DEFAULT_DAYS_BEFORE),
            days_after: days("days_after", DEFAULT_DAYS_AFTER),
        }
    }

    /// 入力欄の値と収集オプションから、送信前のフォームを作る。
    pub fn crawl_form(
        &self,
        urls: &str,
        output_dir: &str,
        event_date: &str,
        days_before: &str,
        days_after: &str,
    ) -> CrawlForm {
        let config = self.config_value();
        let mut known_sources = config
            .as_ref()
            .and_then(ConfigView::new)
            .map(|view| view.event_sources())
            .unwrap_or_default();
        let event_name = match &self.current_event {
            Some(loaded) => {
                // イベントに保存された source（map URL・追加プロンプト）を優先する。
                let event_value = loaded.document.event().to_value();
                let mut from_event = ConfigView::new(&event_value)
                    .map(|view| view.event_sources())
                    .unwrap_or_default();
                from_event.retain(|source| !source.url.is_empty());
                if from_event.is_empty() {
                    // 旧形式は map_config の URL 対応表、または単独の map_url を持つ。
                    let event = loaded.document.event();
                    let raw = ["map_config", "map_url"]
                        .into_iter()
                        .map(|key| event.text(key))
                        .find(|s| !s.trim().is_empty())
                        .unwrap_or("");
                    if !raw.is_empty() {
                        from_event = legacy_map_sources(urls, raw);
                    }
                }
                from_event.extend(known_sources);
                known_sources = from_event;
                loaded.document.event_name().trim().to_string()
            }
            None => String::new(),
        };
        CrawlForm {
            project_root: self.root.path().to_path_buf(),
            output_dir: output_dir.to_string(),
            event_name,
            event_date: event_date.to_string(),
            urls: urls.to_string(),
            days_before: days_before.to_string(),
            days_after: days_after.to_string(),
            options: self.crawl_options.clone(),
            known_sources,
        }
    }

    /// 設定検証。外部へは送らず、入力が実行契約を満たすかを Python 側の検証でも確認する。
    pub fn enqueue_validate_crawl(&mut self, form: &CrawlForm) -> Result<i64> {
        let payload = form.validate_payload(self.config_value().as_ref())?;
        self.enqueue_job(Kind::ValidateCrawl, payload, 1)
    }

    /// 巡回・解析の実行予約。外部の AI・サイトへ送るため自動再試行は 1 回だけ（画面の「再試行」で明示的に再実行）。
    pub fn enqueue_run_pipeline(&mut self, form: &CrawlForm) -> Result<i64> {
        let payload = form.run_payload(self.config_value().as_ref())?;
        self.enqueue_job(Kind::RunMainPipeline, payload, 1)
    }

    pub fn enqueue_extract_catalogs(&mut self, form: &CrawlForm) -> Result<i64> {
        let payload = form.extract_payload()?;
        self.enqueue_job(Kind::ExtractTwitterCatalogs, payload, 1)
    }

    /// X URL 再処理を予約する。投稿 URL は `x.com` / `twitter.com` の投稿だけを受け付けて正規化し、
    /// 受付を再処理履歴に保存してからキューへ入れる。履歴を保存できない時はキューへ入れない。
    /// 再処理ジョブの共通の送信内容。ブリッジは再処理でもモデル設定を送信内容からしか読まないので、
    /// 保存済みの `config.yaml`（role・候補順・推論強度）を渡す。選択中のイベントとサークルが対象。
    fn reprocess_base_payload(&self) -> Result<Map<String, Value>> {
        let loaded = self
            .current_event
            .as_ref()
            .context("イベントが選択されていません")?;
        let index = self
            .selected_circle_index
            .context("サークルが選択されていません")?;
        let circle = loaded
            .document
            .circles()
            .get(index)
            .context("サークルが見つかりません")?;
        let event_json = loaded
            .entry
            .json_path
            .strip_prefix(self.root.path())
            .unwrap_or(&loaded.entry.json_path)
            .to_string_lossy()
            .replace('\\', "/");
        let output_dir = loaded.entry.dir.to_string_lossy().replace('\\', "/");
        let config = self.config_value();
        Ok(reprocess_payload(
            config.as_ref(),
            &ReprocessTarget {
                project_root: self.root.path(),
                event_json: &event_json,
                output_dir: &output_dir,
                circle_index: index,
                circle_identity: circle_identity(circle),
                event_date: loaded.document.event().text("date"),
            },
        ))
    }

    /// X URL 再処理を予約する。投稿 URL は `x.com` / `twitter.com` の投稿だけを受け付けて正規化し、
    /// 受付を再処理履歴に保存してからキューへ入れる。履歴を保存できない時はキューへ入れない。
    pub fn enqueue_reprocess_x_url(&mut self, post_url: &str) -> Result<i64> {
        let trimmed = post_url.trim();
        ensure!(
            !trimmed.is_empty(),
            "X (Twitter) の投稿 URL を入力してください"
        );
        let url = safe_post_url(trimmed).context(
            "X (Twitter) の投稿 URL を確認してください（https://x.com/<ユーザー>/status/<数字> の形式）",
        )?;
        let mut payload = self.reprocess_base_payload()?;
        let (Some(loaded), Some(index)) = (&self.current_event, self.selected_circle_index) else {
            anyhow::bail!("サークルが選択されていません");
        };
        let circle = loaded
            .document
            .circles()
            .get(index)
            .context("サークルが見つかりません")?;
        let now_nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seed = format!("{}\n{index}\n{url}\n{now_nanos}", loaded.entry.dir_name);
        let run_id = format!("reprocess-post-{}", &sha256_hex(seed.as_bytes())[..32]);
        let record = ReprocessRecord {
            id: run_id.clone(),
            state: ReprocessState::Accepted,
            name: circle.name().to_string(),
            row: i64::try_from(index).unwrap_or(0) + 1,
            event: loaded.entry.dir_name.clone(),
            url: url.clone(),
            identity: Some(circle_identity(circle)),
        };
        reprocess_log::append(&self.root, &record).map_err(|e| {
            anyhow::anyhow!(
                "再処理の受付をログに保存できなかったため、キューに追加していません: {e}"
            )
        })?;
        payload.insert("post_url".into(), json!(url));
        payload.insert("run_id".into(), json!(run_id));
        // 履歴の記録用（ブリッジは使わない）。
        payload.insert("circle_name".into(), json!(circle.name()));
        payload.insert("event_slug".into(), json!(loaded.entry.dir_name));
        self.enqueue_job(Kind::ReprocessCircleFromPost, Value::Object(payload), 1)
    }

    /// おしながき画像からの再解析を予約する。相対パスは選択中のイベントのフォルダ、次に
    /// プロジェクトのフォルダから探し、見つからなければ予約しない（ブリッジは作業フォルダ基準で探す）。
    pub fn enqueue_reprocess_image(&mut self, image_path: &str) -> Result<i64> {
        let trimmed = image_path.trim();
        ensure!(!trimmed.is_empty(), "再解析する画像パスを入力してください");
        let mut payload = self.reprocess_base_payload()?;
        // おしながき投稿の role は X URL 再処理だけが使う（画像の再解析は画像 role の設定を使う）。
        payload.remove("oshinagaki_post");
        let event_dir = self
            .current_event
            .as_ref()
            .map(|loaded| loaded.entry.dir.clone())
            .context("イベントが選択されていません")?;
        let given = Path::new(trimmed);
        let found = if given.is_absolute() {
            Some(given.to_path_buf()).filter(|path| path.is_file())
        } else {
            [event_dir, self.root.path().to_path_buf()]
                .into_iter()
                .map(|base| base.join(given))
                .find(|path| path.is_file())
        };
        let resolved = found.with_context(|| format!("画像ファイルが見つかりません: {trimmed}"))?;
        let file_name = resolved
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        payload.insert(
            "image_path".into(),
            json!(resolved.to_string_lossy().replace('\\', "/")),
        );
        payload.insert("image_filename".into(), json!(file_name));
        self.enqueue_job(Kind::ReprocessCircleFromImage, Value::Object(payload), 1)
    }

    pub fn cancel_job(&mut self, id: i64) -> Result<bool> {
        let q = self.open_queue()?;
        let ok = q.cancel(id)?;
        self.refresh_queue();
        Ok(ok)
    }

    pub fn retry_job(&mut self, id: i64) -> Result<bool> {
        let q = self.open_queue()?;
        let ok = q.retry(id)?;
        self.refresh_queue();
        Ok(ok)
    }

    pub fn start_queue_worker(&mut self, workers: usize) -> Result<bool> {
        if self.worker_running.load(Ordering::SeqCst) {
            return Ok(false);
        }
        let q = self.open_queue()?;
        let root_path = self.root.path().to_path_buf();
        let python_exe = PathBuf::from(&self.desktop_config.python_exe);
        let timeout = Duration::from_millis(self.desktop_config.timeout_ms);
        let flag = self.worker_running.clone();
        let msg_slot = self.worker_message.clone();
        let workers = workers.clamp(1, 8);
        let log_queue = q.clone();

        self.worker_running.store(true, Ordering::SeqCst);
        let worker = std::thread::Builder::new()
            .name("eap-queue-worker".into())
            .spawn(move || {
                let result = q.drain(workers, |id, job| {
                    execute_queued_job(&root_path, &python_exe, &log_queue, id, job, timeout)
                });
                if let Ok(mut guard) = msg_slot.lock() {
                    *guard = Some(match result {
                        Ok(()) => "キュー処理が完了しました".to_string(),
                        Err(e) => format!("キュー処理エラー: {e}"),
                    });
                }
                flag.store(false, Ordering::SeqCst);
            });
        if let Err(error) = worker {
            self.worker_running.store(false, Ordering::SeqCst);
            return Err(error).context("キューワーカーを開始できません");
        }
        Ok(true)
    }

    // ---- モバイル同期・Rust ネイティブ ZIP ----

    pub fn export_current_event_zip(&mut self, include_shared_settings: bool) -> Result<PathBuf> {
        let loaded = self
            .current_event
            .as_ref()
            .context("エクスポートするイベントを選択してください")?;
        let export_dir = self.root.runtime_dir().join("exports");
        fs::create_dir_all(&export_dir)?;
        let zip_path = export_dir.join(format!("{}_mobile.zip", loaded.entry.dir_name));
        let report = create_mobile_zip(&MobileZipParams {
            event_json: loaded.entry.json_path.clone(),
            output_dir: loaded.entry.dir.clone(),
            zip_output_path: zip_path.clone(),
            include_shared_settings,
            project_root: Some(self.root.path().to_path_buf()),
        })?;
        self.last_export_report = Some(format!(
            "単一イベントZIP生成完了: {} ({} bytes / サークル画像 {} / 頒布物画像 {} / マップ {} / 標準カット {})",
            report.zip_path,
            report.total_size,
            report.circle_images,
            report.item_images,
            report.map_images,
            report.default_cuts
        ));
        Ok(zip_path)
    }

    pub fn export_full_sync_zip(&mut self) -> Result<PathBuf> {
        let export_dir = self.root.runtime_dir().join("exports");
        fs::create_dir_all(&export_dir)?;
        let zip_path = export_dir.join("eventtrail_full_sync.zip");
        let report = create_mobile_full_sync_zip(&FullSyncZipParams {
            project_root: Some(self.root.path().to_path_buf()),
            zip_output_path: zip_path.clone(),
        })?;
        self.last_export_report = Some(format!(
            "全イベント一括ZIP生成完了: {} ({} イベント / {} ファイル / {} 画像 / {} bytes)",
            report.zip_path,
            report.event_count,
            report.file_count,
            report.image_count,
            report.total_size
        ));
        Ok(zip_path)
    }

    pub fn start_file_distribution(&mut self, file_path: &Path, port: u16) -> Result<String> {
        self.stop_file_distribution();
        // 配布と端末同期は、既存の Android アプリとの契約で同じ固定ポートを使う。同時には動かせない。
        ensure!(
            self.sync_session.is_none(),
            "端末との同期がポート {port} を使用中です。同期を停止してから配布を開始してください"
        );
        ensure!(
            file_path.is_file(),
            "配布ファイルが見つかりません: {}",
            file_path.display()
        );
        let file_name = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .context("ファイル名が不正です")?
            .to_string();
        let bytes = fs::read(file_path)?;
        let router = distribution(self.local_ip, &file_name, bytes.into())?;
        let ip = self.local_ip;
        let url = format!("http://{ip}:{port}/{file_name}");
        // ポートは起動前に確保する。使用中・権限なしなら、成功を表示せずエラーにする。
        let listener = std::net::TcpListener::bind((ip, port)).map_err(|e| {
            anyhow::anyhow!("配布ポート {ip}:{port} を確保できません（他のアプリが使用中の可能性があります）: {e}")
        })?;
        listener.set_nonblocking(true)?;
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();

        std::thread::Builder::new()
            .name("eap-distribution".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                rt.block_on(async move {
                    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
                        return;
                    };
                    let service =
                        router.into_make_service_with_connect_info::<std::net::SocketAddr>();
                    tokio::select! {
                        _ = axum::serve(listener, service) => {}
                        _ = stop_rx => {}
                    }
                });
            })
            .context("配布サーバーのスレッドを起動できません")?;

        self.distribution_server = Some(DistributionHandle {
            url: url.clone(),
            file_name,
            stop_tx: Arc::new(Mutex::new(Some(stop_tx))),
        });
        Ok(url)
    }

    pub fn stop_file_distribution(&mut self) {
        if let Some(handle) = self.distribution_server.take() {
            handle.stop();
        }
    }

    pub fn find_apk_candidate(&self) -> Option<PathBuf> {
        let candidates = [
            self.root
                .path()
                .join("shopping-app/android/app/build/outputs/apk/release/app-release.apk"),
            self.root
                .path()
                .join("shopping-app/android/app/build/outputs/apk/debug/app-debug.apk"),
            self.root.path().join("EventTrail.apk"),
        ];
        candidates.into_iter().find(|p| p.is_file())
    }

    // ---- 設定・.env・circle_master ----

    pub fn reload_settings(&mut self) {
        let default_root = self.root.path().to_string_lossy().into_owned();
        if let Ok(cfg) = load_desktop_config(&self.desktop_config_path, &default_root) {
            self.desktop_config = cfg;
        }
        let cfg_store = ConfigStore::new(self.root.config_yaml());
        self.config_yaml_raw = cfg_store.load_raw().ok().flatten().unwrap_or_default();
        // 読めない config.yaml では、role の下書きを空にして保存できない状態にする。
        let config = cfg_store
            .load_value()
            .unwrap_or_else(|_| Value::Object(Map::new()));
        let probe = std::mem::take(&mut self.settings.probe);
        self.settings.load_from_config(&config);
        self.settings.probe = probe;
        let env_file = EnvFile::new(self.root.dotenv());
        if let Ok(keys) = env_file.load_keys() {
            self.env_keys = keys;
        }
        self.settings.event_monitor_saved = env_file
            .load_all()
            .ok()
            .and_then(|all| all.get(EVENT_MONITOR_PATH_KEY).cloned())
            .unwrap_or_default();
        self.settings.event_monitor = event_monitor::check(&self.settings.event_monitor_saved);
        self.refresh_cookie_status();
        self.reload_circle_master_stats();
    }

    /// `cookies/` の簡易確認（読み取りだけ。ファイル名・中身は保持しない）。
    pub fn refresh_cookie_status(&mut self) {
        self.settings.cookie = Some(
            scan_cookie_directory(&self.root.cookies_dir())
                .map_err(|issue| issue.message().to_string()),
        );
    }

    /// 1 つの role の下書きを `config.yaml` の現行と同じキーへ保存する。入力欄のモデルを反映し、
    /// 選べない effort は対応する値へ寄せる。失敗した時は `config.yaml` を変えない。
    /// 読み直した role の添字を返す（入力欄を戻す対象）。
    pub fn save_llm_role(
        &mut self,
        role_index: usize,
        primary_model: &str,
        fallback_model: &str,
    ) -> Result<Vec<usize>> {
        let draft = self
            .settings
            .roles
            .get_mut(role_index)
            .context("設定する role が見つかりません")?;
        draft.set_model(Which::Primary, primary_model);
        if draft.fallback_enabled && !fallback_model.trim().is_empty() {
            draft.set_model(Which::Fallback, fallback_model);
        }
        let draft = draft.clone();
        let store = ConfigStore::new(self.root.config_yaml());
        store
            .update(|config| draft.apply(config))
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        // 保存した role だけを読み直す（他の role の未保存の編集は残す）。画像 role の予備を
        // 継承している投稿 role は、継承元が変わるので一緒に読み直す。
        self.config_yaml_raw = store.load_raw().ok().flatten().unwrap_or_default();
        let config = store
            .load_value()
            .unwrap_or_else(|_| Value::Object(Map::new()));
        let post_index = SettingsModel::role_index(eap_core::config::Role::OshinagakiPost);
        let mut reload = vec![role_index];
        if ROLES.get(role_index) == Some(&eap_core::config::Role::Vision)
            && self
                .settings
                .roles
                .get(post_index)
                .is_some_and(|post| post.fallback_inherited)
        {
            reload.push(post_index);
        }
        for index in &reload {
            self.settings.reload_role(*index, &config);
        }
        Ok(reload)
    }

    /// Grok 検索の有効・方式を保存する。
    pub fn save_grok_search(&mut self, enabled: bool, mode: &str) -> Result<()> {
        let store = ConfigStore::new(self.root.config_yaml());
        store
            .update(|config| apply_grok_search(config, enabled, mode))
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.config_yaml_raw = store.load_raw().ok().flatten().unwrap_or_default();
        let config = store
            .load_value()
            .unwrap_or_else(|_| Value::Object(Map::new()));
        self.settings.reload_grok(&config);
        Ok(())
    }

    /// Grok の疎通確認を、明示操作 1 回につき 1 回だけバックグラウンドで始める。
    /// 実行中は何もしない（`false`）。結果は `poll_grok_probe` で取り込む。
    pub fn start_grok_probe(&mut self) -> bool {
        self.start_grok_probe_for(self.settings.grok_mode.clone())
    }

    pub fn start_grok_probe_for(&mut self, mode: String) -> bool {
        if !self.grok_probe.begin() {
            return false;
        }
        self.settings.probe = ProbeState::Running { mode: mode.clone() };
        let slot = self.grok_probe.clone();
        let root = self.root.path().to_path_buf();
        let python = PathBuf::from(&self.desktop_config.python_exe);
        std::thread::spawn(move || {
            let outcome =
                probe_grok_search(&root, &root, &python, &mode).map_err(|e| format!("{e}"));
            slot.finish(outcome);
        });
        true
    }

    /// 完了した疎通確認の結果を取り込む。取り込んだら `true`。
    pub fn poll_grok_probe(&mut self) -> bool {
        let Some(outcome) = self.grok_probe.take() else {
            return false;
        };
        let mode = match &self.settings.probe {
            ProbeState::Running { mode } => mode.clone(),
            _ => self.settings.grok_mode.clone(),
        };
        self.settings.probe = match outcome {
            Ok(probe) => ProbeState::Done { mode, probe },
            Err(reason) => ProbeState::Failed { mode, reason },
        };
        true
    }

    /// EventMonitor の場所を `.env` の `EVENT_AUTOPIN_EVENT_MONITOR_PATH` へ保存する（空なら削除）。
    /// 使えない場所は保存しない。他のキー・コメントは残る。
    pub fn save_event_monitor_path(&mut self, value: &str) -> Result<bool> {
        let check = event_monitor::check(value);
        if let event_monitor::EventMonitorCheck::Invalid(reason) = check {
            anyhow::bail!("EventMonitor の場所を保存できません: {reason}");
        }
        let changed = EnvFile::new(self.root.dotenv())
            .save_value(EVENT_MONITOR_PATH_KEY, value)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.reload_settings();
        Ok(changed)
    }

    /// 設定画面の role 名（保存結果の表示用）。
    pub fn role_name(&self, role_index: usize) -> &'static str {
        ROLES.get(role_index).map_or("", |role| role_label(*role))
    }

    pub fn reload_circle_master_stats(&mut self) {
        let cm_store =
            CircleMasterStore::new(self.root.circle_master_json(), self.root.default_cuts_dir());
        if let Ok(loaded) = cm_store.load() {
            let total_circles = loaded.master.len();
            let default_cuts_registered = loaded
                .master
                .entries()
                .filter(|(_, c)| !c.text("default_cut").is_empty())
                .count();
            let default_cut_files = fs::read_dir(self.root.default_cuts_dir())
                .ok()
                .map(|rd| {
                    rd.filter_map(Result::ok)
                        .filter(|e| e.path().is_file())
                        .count()
                })
                .unwrap_or(0);
            self.circle_master_stats = CircleMasterStats {
                total_circles,
                default_cuts_registered,
                default_cut_files,
                existed: loaded.existed,
            };
        }
    }

    pub fn save_desktop_settings(
        &mut self,
        python_exe: &str,
        timeout_ms_str: &str,
        ocr_mode: &str,
        ocr_model: &str,
    ) -> Result<()> {
        let mut cfg = self.desktop_config.clone();
        if !python_exe.trim().is_empty() {
            cfg.python_exe = python_exe.trim().to_string();
        }
        if !timeout_ms_str.trim().is_empty() {
            let ms = timeout_ms_str
                .trim()
                .parse::<u64>()
                .context("タイムアウトは正の整数 (ms) で入力してください")?;
            cfg.timeout_ms = ms;
        }
        cfg.unlimited_ocr_mode = ocr_mode.trim().to_string();
        cfg.unlimited_ocr_model = ocr_model.trim().to_string();
        let cfg = cfg.normalized();
        save_desktop_config(&self.desktop_config_path, &cfg).map_err(|e| anyhow::anyhow!("{e}"))?;
        self.desktop_config = cfg;
        Ok(())
    }

    pub fn save_config_yaml_patch(&mut self, yaml_patch: &str) -> Result<()> {
        let store = ConfigStore::new(self.root.config_yaml());
        store
            .save_merged(yaml_patch)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.reload_settings();
        Ok(())
    }

    pub fn save_env_api_keys(&mut self, keys: EnvKeys) -> Result<bool> {
        let env_file = EnvFile::new(self.root.dotenv());
        let changed = env_file
            .save_keys(&keys)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.env_keys = keys;
        Ok(changed)
    }

    // ---- 画像ビューア ----

    pub fn open_viewer(
        &mut self,
        title: impl Into<String>,
        images: Vec<ViewerImage>,
        index: usize,
    ) {
        if images.is_empty() {
            return;
        }
        let clamped = index.min(images.len() - 1);
        self.viewer = Some(ViewerState {
            title: title.into(),
            images,
            current_index: clamped,
            zoom: 1.0,
            circle: None,
            circle_order: Vec::new(),
        });
    }

    pub fn close_viewer(&mut self) {
        self.viewer = None;
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        self.stop_single_event_sync();
        self.stop_file_distribution();
    }
}

/// 再処理の対象サークルの識別（一覧の並びが変わっていないかをブリッジが確かめる）。
fn circle_identity(circle: &Circle) -> Value {
    json!({
        "name": circle.name(),
        "penname": circle.penname(),
        "space": circle.space(),
        "hall": circle.hall(),
    })
}

/// 永続キューのジョブ 1 件を実行し、結果の要約をキューのログへ残す。X URL 再処理は、処理中・
/// 成功・失敗を再処理履歴へ記録する（履歴の保存失敗は処理を止めず、キューのログへ残す）。
pub fn execute_queued_job(
    root: &Path,
    python: &Path,
    queue: &Queue,
    id: i64,
    job: Job,
    timeout: Duration,
) -> Result<()> {
    let kind = job.kind;
    let data_root = DataRoot::new(root);
    let history = reprocess_history_record(kind, &job.payload);
    let note = |state: ReprocessState| {
        if let Some(record) = &history {
            let mut record = record.clone();
            record.state = state;
            if let Err(error) = reprocess_log::append(&data_root, &record) {
                let _ = queue.log(
                    id,
                    "warn",
                    &format!("再処理履歴を保存できませんでした: {error}"),
                );
            }
        }
    };
    note(ReprocessState::Running);
    let payload = job.payload.clone();
    let outcome = run_job(job, root, python, Some(timeout));
    note(if outcome.is_ok() {
        ReprocessState::Succeeded
    } else {
        ReprocessState::Failed
    });
    let response = outcome?;
    // サイト解析のプレビューは、結果の一覧を画面で見せるために保存する（ログには要約だけ）。
    if let Err(error) = persist_job_result(root, kind, &payload, &response) {
        let _ = queue.log(
            id,
            "warn",
            &format!("解析結果を保存できませんでした: {error}"),
        );
    }
    for (level, line) in result_log_lines(kind, &response) {
        let _ = queue.log(id, level, &line);
    }
    Ok(())
}

/// X URL 再処理のジョブから、履歴に残す記録（状態は呼び出し側が決める）を作る。
/// ほかの種類のジョブ、または履歴に使えない投稿 URL では `None`。
fn reprocess_history_record(kind: Kind, payload: &Value) -> Option<ReprocessRecord> {
    if kind != Kind::ReprocessCircleFromPost {
        return None;
    }
    Some(ReprocessRecord {
        id: payload["run_id"].as_str()?.to_string(),
        state: ReprocessState::Accepted,
        name: payload["circle_name"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        row: payload["circle_index"].as_i64()? + 1,
        event: payload["event_slug"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        url: safe_post_url(payload["post_url"].as_str()?)?,
        identity: None,
    })
}

/// イベントディレクトリと `event.maps[]` からマップ画像一覧を構築する。
pub fn discover_maps(event_dir: &Path, doc: &EventDocument) -> Vec<MapSlot> {
    let mut slots = Vec::new();
    let mut seen_numbers = HashSet::new();

    if let Some(arr) = doc.event().array("maps") {
        for (i, item) in arr.iter().enumerate() {
            let (filename, map_number) = match item {
                Value::String(s) => (s.as_str(), (i + 1) as i64),
                Value::Object(obj) => {
                    let fname = obj
                        .get("filename")
                        .or_else(|| obj.get("path"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let num = obj
                        .get("map_number")
                        .and_then(Value::as_i64)
                        .unwrap_or((i + 1) as i64);
                    (fname, num)
                }
                _ => continue,
            };
            if filename.is_empty() {
                continue;
            }
            let abs = event_dir.join(filename);
            if abs.is_file() && seen_numbers.insert(map_number) {
                slots.push(MapSlot {
                    map_number,
                    filename: filename.to_string(),
                    abs_path: abs,
                });
            }
        }
    }

    // `maps/` フォルダにある未登録の map 画像も補完検出する。
    let maps_dir = event_dir.join("maps");
    if let Ok(read) = fs::read_dir(&maps_dir) {
        let mut files: Vec<PathBuf> = read
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        for abs in files {
            if slots.iter().any(|s| s.abs_path == abs) {
                continue;
            }
            let mut next_num = 1_i64;
            while seen_numbers.contains(&next_num) {
                next_num += 1;
            }
            seen_numbers.insert(next_num);
            let rel = abs
                .strip_prefix(event_dir)
                .unwrap_or(&abs)
                .to_string_lossy()
                .replace('\\', "/");
            slots.push(MapSlot {
                map_number: next_num,
                filename: rel,
                abs_path: abs,
            });
        }
    }

    slots.sort_by_key(|s| s.map_number);
    slots
}

pub fn detect_local_ipv4() -> Ipv4Addr {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
        && sock.connect("8.8.8.8:80").is_ok()
        && let Ok(std::net::SocketAddr::V4(addr)) = sock.local_addr()
        && addr.ip().is_private()
    {
        return *addr.ip();
    }
    Ipv4Addr::LOCALHOST
}

/// 明示ルートを優先し、通常起動では旧版のEXE横の設定ファイルを使う。
pub fn resolve_startup_paths(cli_override: Option<PathBuf>) -> Result<(PathBuf, PathBuf)> {
    let env_root = std::env::var_os("EAP_PROJECT_ROOT").and_then(|value| {
        (!value.to_string_lossy().trim().is_empty()).then_some(PathBuf::from(value))
    });
    let cwd = std::env::current_dir()?;
    let executable = std::env::current_exe().ok();
    startup_paths(
        cli_override.or(env_root),
        executable.as_deref().and_then(Path::parent),
        &cwd,
    )
}

fn startup_paths(
    explicit_root: Option<PathBuf>,
    executable_dir: Option<&Path>,
    cwd: &Path,
) -> Result<(PathBuf, PathBuf)> {
    if let Some(root) = explicit_root {
        let config = root.join("desktop.config.json");
        return Ok((root, config));
    }
    let home = match executable_dir {
        Some(dir)
            if dir.join("desktop.config.json").try_exists()?
                || dir.join("events").is_dir()
                || dir.join("config.yaml").is_file() =>
        {
            dir
        }
        _ => cwd,
    };
    let config_path = home.join("desktop.config.json");
    let config = load_desktop_config(&config_path, &home.to_string_lossy())?;
    let root = if config.project_root.trim().is_empty() {
        home.to_path_buf()
    } else {
        home.join(config.project_root.trim())
    };
    ensure!(
        root.is_dir(),
        "設定されたデータルートが見つかりません: {}",
        root.display()
    );
    Ok((root, config_path))
}

fn legacy_map_sources(urls: &str, raw: &str) -> Vec<eap_core::config::EventSource> {
    use eap_pipeline::crawl::parse_urls;
    let mut sources = parse_urls(urls)
        .0
        .into_iter()
        .enumerate()
        .map(|(i, url)| eap_core::config::EventSource {
            url,
            name: format!("ソース{}", i + 1),
            map_urls: Vec::new(),
            catalog_additional_prompt: String::new(),
        })
        .collect::<Vec<_>>();
    let mut plain = Vec::new();
    let mut explicit = false;
    let append = |list: &mut Vec<String>, maps: &[String]| {
        for map in maps {
            if !list.contains(map) {
                list.push(map.clone());
            }
        }
    };
    for line in raw.lines() {
        if let Some((keys, values)) = line.split_once("=>").or_else(|| line.split_once("->")) {
            explicit = true;
            let keys = parse_urls(keys).0;
            let maps = parse_urls(values).0;
            for source in &mut sources {
                if keys.contains(&source.url) {
                    append(&mut source.map_urls, &maps);
                }
            }
        } else {
            append(&mut plain, &parse_urls(line).0);
        }
    }
    let positional = !explicit && sources.len() == plain.len();
    for (i, source) in sources.iter_mut().enumerate() {
        append(
            &mut source.map_urls,
            if positional { &plain[i..=i] } else { &plain },
        );
    }
    sources
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_uses_legacy_exe_config_and_keeps_it_next_to_the_executable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().join("installation");
        let data = dir.path().join("custom-data");
        fs::create_dir(&home)?;
        fs::create_dir(&data)?;
        let config_path = home.join("desktop.config.json");
        let config = DesktopConfig::new(data.to_string_lossy());
        save_desktop_config(&config_path, &config)?;

        let (root, path) = startup_paths(None, Some(&home), dir.path())?;
        assert_eq!(&root, &data);
        assert_eq!(&path, &config_path);
        let mut state = AppState::load_with_desktop_config(root, path);
        state.save_desktop_settings("selected-python.exe", "", "auto", "")?;
        let saved = load_desktop_config(&config_path, "")?;
        assert_eq!(saved.python_exe, "selected-python.exe");
        assert_eq!(saved.project_root, data.to_string_lossy());
        assert!(!data.join("desktop.config.json").exists());

        assert_eq!(
            startup_paths(Some(home.clone()), Some(&home), dir.path())?,
            (home.clone(), config_path.clone())
        );
        let missing = dir.path().join("missing-data");
        save_desktop_config(&config_path, &DesktopConfig::new(missing.to_string_lossy()))?;
        assert!(startup_paths(None, Some(&home), dir.path()).is_err());
        Ok(())
    }

    fn sample_workspace() -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::create_dir_all(root.join("events"))?;
        fs::write(
            root.join("config.yaml"),
            "text_llm_provider: openai\nmodels:\n  - gpt-5.4\n",
        )?;
        Ok(dir)
    }

    #[test]
    fn close_saves_edits_and_keeps_conflicting_changes_in_memory() -> Result<()> {
        let dir = sample_workspace()?;
        let mut state = AppState::load(dir.path().to_path_buf());
        assert!(state.prepare_to_close());
        state.create_new_event("即売会", "", "", "")?;
        state.add_circle("保存対象", "", "")?;
        assert!(state.prepare_to_close());
        assert!(!state.dirty);
        let mut other = AppState::load(dir.path().to_path_buf());
        assert_eq!(other.events[0].circles_count, 1);
        other.add_circle("他の編集", "", "")?;
        other.save_current_event()?;
        state.add_circle("未保存の編集", "", "")?;
        assert!(!state.prepare_to_close());
        assert!(state.dirty);
        assert!(state.banner.as_ref().is_some_and(|b| b.is_error));
        assert_eq!(state.filtered_circle_indices("未保存の編集"), vec![1]);
        let disk = AppState::load(dir.path().to_path_buf());
        assert_eq!(disk.filtered_circle_indices("他の編集"), vec![1]);
        Ok(())
    }

    #[test]
    fn failed_archive_preserves_event_and_edits() -> Result<()> {
        let dir = sample_workspace()?;
        let mut state = AppState::load(dir.path().to_path_buf());
        state.create_new_event("即売会", "", "", "")?;
        state.add_circle("未保存", "", "")?;
        let source = state
            .current_event
            .as_ref()
            .context("event")?
            .entry
            .dir
            .clone();
        assert!(state.delete_current_event().is_err());
        assert!(state.dirty);
        assert!(source.is_dir());
        assert_eq!(state.filtered_circle_indices("未保存"), vec![0]);
        assert!(state.prepare_to_close());
        fs::rename(&source, dir.path().join("moved"))?;
        assert!(state.delete_current_event().is_err());
        assert!(!state.dirty);
        assert_eq!(state.selected_event_index, Some(0));
        assert_eq!(state.filtered_circle_indices("未保存"), vec![0]);
        fs::rename(dir.path().join("moved"), &source)?;
        assert!(state.prepare_to_close());
        state.delete_current_event()?;
        assert!(state.current_event.is_none());
        Ok(())
    }

    #[test]
    fn event_circle_item_pin_and_save_roundtrip() -> Result<()> {
        let dir = sample_workspace()?;
        let mut state = AppState::load(dir.path().to_path_buf());
        let created =
            state.create_new_event("テスト即売会", "2025-05-01", "東京", "https://example.com")?;
        assert!(!created.is_empty());
        assert_eq!(state.events.len(), 1);

        let c_idx = state.add_circle("青空文庫", "あおい", "A-01")?;
        assert_eq!(c_idx, 0);
        state.add_item(c_idx, "新刊セット", "1500", "新刊")?;
        assert_eq!(state.budget_summary().planned_yen, 1500);
        assert_eq!(state.budget_summary().remaining_yen, 1500);

        assert_eq!(state.cycle_item_status(c_idx, 0)?, PurchaseStatus::Bought);
        assert_eq!(state.budget_summary().bought_yen, 1500);
        assert_eq!(state.budget_summary().remaining_yen, 0);

        state.place_pin_for_selected(0.25, 0.75)?;
        assert_eq!(state.find_nearest_pin(0.26, 0.74, 0.05), Some(0));
        state.add_calibration_for_selected(0.25, 0.75)?;

        let written = state.save_current_event()?;
        assert!(written);
        assert!(!state.dirty);

        // 再読込で全データ・過去出展検索が一致することを確認。
        let mut reloaded = AppState::load(dir.path().to_path_buf());
        assert_eq!(reloaded.events.len(), 1);
        assert_eq!(reloaded.events[0].circles_count, 1);
        assert_eq!(reloaded.events[0].pins_count, 1);
        reloaded.run_history_search("アオイ");
        let resp = reloaded
            .history_result
            .as_ref()
            .context("history_result should exist")?;
        assert_eq!(resp.total_matches, 1);
        Ok(())
    }

    #[test]
    fn large_circle_list_filter_is_fast() -> Result<()> {
        let dir = sample_workspace()?;
        let mut state = AppState::load(dir.path().to_path_buf());
        state.create_new_event("大規模イベント", "2026-08-15", "ビッグサイト", "")?;
        let loaded = state.current_event.as_mut().context("event")?;
        for i in 0..1500 {
            let mut rec = Record::new();
            rec.set("name", format!("サークル_{i:04}"));
            rec.set("penname", format!("作家_{i:04}"));
            rec.set("space", format!("A-{:02}", i % 99 + 1));
            rec.set("checked", (i % 4) as i64);
            loaded.document.circles_mut().push(Circle::from(rec));
        }

        let start = std::time::Instant::now();
        let all = state.filtered_circle_indices("");
        let hit = state.filtered_circle_indices("サークル_0777");
        let elapsed = start.elapsed();

        assert_eq!(all.len(), 1500);
        assert_eq!(hit, vec![777]);
        assert!(elapsed.as_millis() < 250, "filtering took {elapsed:?}");
        Ok(())
    }

    #[test]
    fn queue_enqueue_cancel_retry_and_zip_export() -> Result<()> {
        let dir = sample_workspace()?;
        let mut state = AppState::load(dir.path().to_path_buf());
        state.create_new_event("同期イベント", "2026-09-01", "大阪", "")?;
        state.add_circle("テストサークル", "筆者", "B-02")?;
        state.save_current_event()?;

        let job_id = state.enqueue_job(Kind::Ping, json!({}), 2)?;
        assert!(
            state
                .queue_jobs
                .iter()
                .any(|j| j.id == job_id && j.state == "queued")
        );
        assert!(state.cancel_job(job_id)?);
        assert!(
            state
                .queue_jobs
                .iter()
                .any(|j| j.id == job_id && j.state == "cancelled")
        );
        assert!(state.retry_job(job_id)?);
        assert!(
            state
                .queue_jobs
                .iter()
                .any(|j| j.id == job_id && j.state == "retry")
        );

        let zip_path = state.export_current_event_zip(false)?;
        assert!(zip_path.is_file());
        let full_zip = state.export_full_sync_zip()?;
        assert!(full_zip.is_file());
        Ok(())
    }

    #[test]
    fn settings_and_env_keys_persist_safely() -> Result<()> {
        let dir = sample_workspace()?;
        let mut state = AppState::load(dir.path().to_path_buf());
        state.save_desktop_settings("py", "40000000", "auto", "yomitoku")?;
        state.save_config_yaml_patch("days_before: 14\n")?;
        let changed = state.save_env_api_keys(EnvKeys {
            openai_api_key: "sk-test-123".into(),
            ..Default::default()
        })?;
        assert!(changed);

        let reloaded = AppState::load(dir.path().to_path_buf());
        assert_eq!(reloaded.desktop_config.timeout_ms, 40_000_000);
        assert_eq!(reloaded.desktop_config.unlimited_ocr_model, "yomitoku");
        assert!(reloaded.config_yaml_raw.contains("days_before: 14"));
        assert_eq!(reloaded.env_keys.configured_names(), vec!["OPENAI_API_KEY"]);
        Ok(())
    }
    fn viewer(count: usize) -> ViewerState {
        ViewerState {
            title: "t".into(),
            images: (0..count)
                .map(|i| ViewerImage {
                    label: format!("画像{i}"),
                    path: PathBuf::from(format!("img{i}.png")),
                })
                .collect(),
            current_index: 0,
            zoom: 1.0,
            circle: None,
            circle_order: Vec::new(),
        }
    }

    #[test]
    fn viewer_steps_wrap_around_and_zoom_is_clamped() {
        let mut state = viewer(3);
        state.prev();
        assert_eq!(state.current_index, 2, "先頭から前へ戻ると末尾");
        state.next();
        assert_eq!(state.current_index, 0, "末尾から次へ進むと先頭");
        state.next();
        assert_eq!(state.current().unwrap().label, "画像1");
        // 倍率は 40%〜400%。
        for _ in 0..40 {
            state.zoom_in();
        }
        assert_eq!(state.zoom, ViewerState::MAX_ZOOM);
        for _ in 0..40 {
            state.zoom_out();
        }
        assert_eq!(state.zoom, ViewerState::MIN_ZOOM);
        state.reset_zoom();
        assert_eq!(state.zoom, 1.0);
        // 画像が無い状態でも落ちない。
        let mut empty = viewer(0);
        empty.next();
        empty.prev();
        assert!(empty.current().is_none());
    }

    #[test]
    fn viewer_opens_only_with_images_and_clamps_the_start_index() {
        let dir = sample_workspace().unwrap();
        let mut state = AppState::load(dir.path().to_path_buf());
        state.open_viewer("空", Vec::new(), 0);
        assert!(state.viewer.is_none(), "画像が無ければ開かない");
        let images = viewer(2).images;
        state.open_viewer("二枚", images, 9);
        assert_eq!(state.viewer.as_ref().unwrap().current_index, 1);
        state.close_viewer();
        assert!(state.viewer.is_none());
    }
}
