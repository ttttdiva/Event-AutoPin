//! 旧版（Tauri）にあって新版に欠けていた機能の状態側（GUI 非依存で単体テストできる部分）。
//!
//! - 画像ビューアのサークル間の移動とズーム位置の補正
//! - `circle_master.json` のお気に入り・ジャンルの編集
//! - Foam の感想ノート作成
//! - プロバイダー API からのモデル一覧、自己更新
//! - サイト解析のプレビュー・修正指示つき再解析、マップの自動ピン配置、Unlimited OCR の診断の起動口
//!
//! 外部へ送る操作（モデル一覧・更新確認・解析）は、画面の明示操作 1 回につき 1 回だけ起動する。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};
use eap_core::circle_master::CircleMaster;
use eap_pipeline::crawl::{
    auto_place_payload, ocr_doctor_payload, reparse_payload, site_preview_payload,
};
use eap_pipeline::model_catalog::{
    CatalogModel, ModelCatalog, catalog_provider, fetch_model_catalog,
};
use eap_pipeline::queue::Kind;
use eap_pipeline::site_preview::SitePreview;
use eap_pipeline::update::{self, UpdateInfo};
use eap_store::circle_master_store::CircleMasterStore;
use eap_store::events::EventStore;
use eap_store::generations::GenerationPolicy;
use serde_json::Value;

use crate::state::{AppState, ViewerState, discover_maps};

/// 配布版の実行ファイル名。自己更新はこの名前のときだけ行う（開発ビルドを書き換えない）。
pub const RELEASE_EXE_NAME: &str = "EventAutoPin.exe";

// ---------------------------------------------------------------------------
// バックグラウンドの受け渡し
// ---------------------------------------------------------------------------

/// バックグラウンド処理 1 つ分の「実行中」と「結果」の受け渡し。
pub struct TaskSlot<T> {
    running: Arc<AtomicBool>,
    result: Arc<Mutex<Option<Result<T, String>>>>,
}

impl<T> Default for TaskSlot<T> {
    fn default() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            result: Arc::new(Mutex::new(None)),
        }
    }
}

impl<T> Clone for TaskSlot<T> {
    fn clone(&self) -> Self {
        Self {
            running: self.running.clone(),
            result: self.result.clone(),
        }
    }
}

impl<T> TaskSlot<T> {
    /// 実行中でなければ `true` を返して実行中にする（二重起動の防止）。
    pub fn begin(&self) -> bool {
        !self.running.swap(true, Ordering::SeqCst)
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn finish(&self, outcome: Result<T, String>) {
        if let Ok(mut guard) = self.result.lock() {
            *guard = Some(outcome);
        }
        self.running.store(false, Ordering::SeqCst);
    }

    /// 完了した結果を 1 度だけ取り出す。
    pub fn take(&self) -> Option<Result<T, String>> {
        if self.is_running() {
            return None;
        }
        self.result.lock().ok().and_then(|mut guard| guard.take())
    }
}

// ---------------------------------------------------------------------------
// 画像ビューア: サークル間の移動とズーム位置の補正
// ---------------------------------------------------------------------------

/// 今の画像（`circle` の `image` 枚目）から `direction`（+1 / -1）へ 1 枚進んだ先。
/// 同じサークルの中を先に進み、端に着いたら `order`（画面の並び）の次のサークルへ移る。
/// 画像が 0 枚のサークルは飛ばす。並びの端では `None`（先頭・末尾を回り込まない）。
/// 今のサークルが並びに無い（絞り込みで外れた）場合も `None`。
pub fn adjacent_image(
    order: &[usize],
    circle: usize,
    image: usize,
    direction: i32,
    image_count: impl Fn(usize) -> usize,
) -> Option<(usize, usize)> {
    let position = order.iter().position(|index| *index == circle)?;
    let count = image_count(circle);
    if image >= count {
        return None;
    }
    if direction >= 0 {
        if image + 1 < count {
            return Some((circle, image + 1));
        }
        order[position + 1..]
            .iter()
            .find(|index| image_count(**index) > 0)
            .map(|index| (*index, 0))
    } else {
        if image > 0 {
            return Some((circle, image - 1));
        }
        order[..position]
            .iter()
            .rev()
            .find_map(|index| match image_count(*index) {
                0 => None,
                count => Some((*index, count - 1)),
            })
    }
}

/// 倍率を `ratio`（新しい倍率 / 古い倍率）倍にしたとき、表示領域の中心が指していた内容の位置を
/// 保つスクロール位置。位置はスクロールの規約（内容の左上が原点・負の値）で、結果は 0 以下。
pub fn anchored_offset(offset: (f32, f32), viewport: (f32, f32), ratio: f32) -> (f32, f32) {
    let axis = |offset: f32, viewport: f32| {
        let center = -offset + viewport / 2.0;
        (-(center * ratio - viewport / 2.0)).min(0.0)
    };
    (axis(offset.0, viewport.0), axis(offset.1, viewport.1))
}

// ---------------------------------------------------------------------------
// 状態
// ---------------------------------------------------------------------------

#[derive(Default)]
pub enum CatalogState {
    #[default]
    Idle,
    Running,
    Done(Box<ModelCatalog>),
    Failed(String),
}

#[derive(Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    Checked(UpdateInfo),
    Downloading(UpdateInfo),
    Ready(UpdateInfo),
    Failed(String),
}

enum UpdateOutcome {
    Checked(UpdateInfo),
    Downloaded(UpdateInfo),
}

/// ジョブの後で、開いているイベントをディスクから読み直した結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventRefresh {
    /// ファイルは変わっていない（または開いているイベントが無い）。
    Unchanged,
    Reloaded,
    /// 未保存の編集があるため、読み直していない。
    KeptUnsaved,
}

/// `AppState` に足す追加機能の状態。
#[derive(Default)]
pub struct Extras {
    pub catalog: CatalogState,
    catalog_slot: TaskSlot<ModelCatalog>,
    pub update: UpdateState,
    update_slot: TaskSlot<UpdateOutcome>,
    /// `circle_master.json` の写し（お気に入り・ジャンルの表示用）。保存のたびに読み直す。
    master: Option<CircleMaster>,
    pub preview: Option<SitePreview>,
    /// 起動時に見つかった、同じ実行ファイル名で動いている別のプロセス（旧版を含む）。
    pub foreign_instances: Vec<u32>,
}

impl Extras {
    pub fn tasks_running(&self) -> bool {
        self.catalog_slot.is_running() || self.update_slot.is_running()
    }
}

impl ViewerState {
    /// サークルの画像を見ているとき、その並びと今のサークル。
    pub fn circle(&self) -> Option<usize> {
        self.circle
    }
}

impl AppState {
    // ---- 画像ビューア ----

    /// サークルの画像ビューアを開く。`order` は画面に出ているサークルの並び（絞り込み後）。
    pub fn open_circle_viewer_in(
        &mut self,
        circle_idx: usize,
        order: Vec<usize>,
        image_idx: usize,
    ) -> bool {
        let images = self.circle_images(circle_idx);
        if images.is_empty() {
            return false;
        }
        let title = self.circle_viewer_title(circle_idx);
        self.open_viewer(title, images, image_idx);
        if let Some(viewer) = self.viewer.as_mut() {
            viewer.circle = Some(circle_idx);
            viewer.circle_order = order;
        }
        true
    }

    fn circle_viewer_title(&self, circle_idx: usize) -> String {
        self.current_event
            .as_ref()
            .and_then(|event| event.document.circles().get(circle_idx))
            .map(|circle| format!("{} [{}]", circle.name(), circle.space()))
            .unwrap_or_else(|| "画像ビューア".into())
    }

    /// 前（-1）・次（+1）の画像へ進む。サークルの画像なら、端で次のサークルへ移る。
    /// 動かなかった（端・並びの外）ときは `false`。サークル以外の画像は同じ一覧の中で回る。
    pub fn viewer_step(&mut self, direction: i32) -> bool {
        let Some(viewer) = self.viewer.as_ref() else {
            return false;
        };
        let Some(circle) = viewer.circle else {
            if let Some(viewer) = self.viewer.as_mut() {
                if direction >= 0 {
                    viewer.next();
                } else {
                    viewer.prev();
                }
            }
            return true;
        };
        let current = viewer.current_index;
        let order = viewer.circle_order.clone();
        let Some((next_circle, next_image)) =
            adjacent_image(&order, circle, current, direction, |index| {
                self.circle_images(index).len()
            })
        else {
            return false;
        };
        if next_circle == circle {
            if let Some(viewer) = self.viewer.as_mut() {
                viewer.current_index = next_image;
                viewer.zoom = 1.0;
            }
            return true;
        }
        let images = self.circle_images(next_circle);
        let title = self.circle_viewer_title(next_circle);
        let Some(viewer) = self.viewer.as_mut() else {
            return false;
        };
        viewer.images = images;
        viewer.title = title;
        viewer.current_index = next_image.min(viewer.images.len().saturating_sub(1));
        viewer.zoom = 1.0;
        viewer.circle = Some(next_circle);
        // 一覧と詳細も、見ているサークルへ合わせる。
        self.selected_circle_index = Some(next_circle);
        self.selected_item_index = None;
        true
    }

    // ---- circle_master のお気に入り・ジャンル ----

    fn master_store(&self) -> CircleMasterStore {
        CircleMasterStore::new(self.root.circle_master_json(), self.root.default_cuts_dir())
    }

    /// 表示用の写しが無ければ読み込む（読めない・無いときは空として扱う）。
    pub fn ensure_circle_master(&mut self) {
        if self.extras.master.is_none() {
            self.extras.master = Some(
                self.master_store()
                    .load()
                    .map(|loaded| loaded.master)
                    .unwrap_or_default(),
            );
        }
    }

    /// サークルのお気に入りとジャンル。`ensure_circle_master` を先に呼ぶこと。
    pub fn circle_master_flags(&self, name: &str, penname: &str) -> (bool, String) {
        match &self.extras.master {
            Some(master) => (
                master.is_favorite(name, penname),
                master.genre(name).unwrap_or_default().to_string(),
            ),
            None => (false, String::new()),
        }
    }

    fn circle_identity_for(&self, circle_idx: usize) -> Result<(String, String)> {
        let circle = self
            .current_event
            .as_ref()
            .context("イベントが選択されていません")?
            .document
            .circles()
            .get(circle_idx)
            .context("サークルが見つかりません")?;
        ensure!(
            !circle.name().trim().is_empty(),
            "サークル名が空のサークルは、サークルマスターに登録できません"
        );
        Ok((circle.name().to_string(), circle.penname().to_string()))
    }

    /// 読み直した最新の `circle_master.json` へ 1 つの変更だけを足して保存する（他の編集を巻き戻さない）。
    fn edit_circle_master<T>(
        &mut self,
        change: impl FnOnce(&mut CircleMaster) -> T,
    ) -> Result<(T, bool)> {
        let store = self.master_store();
        let mut loaded = store.load().map_err(|e| anyhow::anyhow!("{e}"))?;
        let value = change(&mut loaded.master);
        let backup = GenerationPolicy::new(self.root.generation_backups_dir(), 5);
        let written = store
            .save(&loaded.master, loaded.style, Some(&backup))
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.extras.master = Some(loaded.master);
        self.reload_circle_master_stats();
        Ok((value, written))
    }

    /// お気に入りを切り替えて保存する。切替後の状態を返す。
    pub fn toggle_circle_favorite(&mut self, circle_idx: usize) -> Result<bool> {
        let (name, penname) = self.circle_identity_for(circle_idx)?;
        let (now, _) = self.edit_circle_master(|master| {
            if master.is_favorite(&name, &penname) {
                master.clear_favorite(&name, &penname);
                false
            } else {
                master.set_favorite(&name, &penname, true);
                true
            }
        })?;
        Ok(now)
    }

    pub fn display_genre(&self, circle: &eap_core::event::Circle) -> String {
        let (_, genre) = self.circle_master_flags(circle.name(), circle.penname());
        if !genre.is_empty() {
            return genre;
        }
        circle
            .array("genres")
            .and_then(|v| v.first())
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned()
    }

    /// ジャンルを保存する（空欄で消す）。保存した（変更があった）ときは `true`。
    pub fn set_circle_genre(&mut self, circle_idx: usize, genre: &str) -> Result<bool> {
        let (name, _) = self.circle_identity_for(circle_idx)?;
        let genre = genre.trim();
        ensure!(
            !genre.chars().any(char::is_control),
            "ジャンルに改行や制御文字は使えません"
        );
        let (_, written) = self.edit_circle_master(|master| master.set_genre(&name, genre))?;
        if let Some(circle) = self
            .current_event
            .as_mut()
            .and_then(|ev| ev.document.circles_mut().get_mut(circle_idx))
        {
            let mut genres = circle.array("genres").cloned().unwrap_or_default();
            if genres.first().and_then(|v| v.as_str()).unwrap_or_default() != genre {
                if !genres.is_empty() {
                    genres.remove(0);
                }
                if !genre.is_empty() {
                    genres.insert(0, serde_json::json!(genre));
                }
                circle.set("genres", genres);
                self.dirty = true;
                return Ok(true);
            }
        }
        Ok(written)
    }

    // ---- Foam の感想ノート ----

    /// 頒布物の感想ノート（`<foamDir>/<UID>.md`）へ見出しを足し、ノートの場所を返す。
    pub fn create_item_review(&self, circle_idx: usize, item_idx: usize) -> Result<PathBuf> {
        let foam = self.desktop_config.foam_dir.trim();
        ensure!(
            !foam.is_empty(),
            "設定タブで「感想フォルダ（Foam）」を設定してください"
        );
        let foam_dir = PathBuf::from(foam);
        ensure!(
            foam_dir.is_dir(),
            "感想フォルダが見つかりません: {}",
            foam_dir.display()
        );
        let loaded = self
            .current_event
            .as_ref()
            .context("イベントが選択されていません")?;
        let circle = loaded
            .document
            .circles()
            .get(circle_idx)
            .context("サークルが見つかりません")?;
        let item = circle
            .items()
            .find(|item| item.index == item_idx)
            .context("頒布物が見つかりません")?;
        ensure!(!item.name().trim().is_empty(), "頒布物名を入力してください");
        let event_name = loaded.document.event_name().trim();
        ensure!(!event_name.is_empty(), "イベント名が設定されていません");
        let entry = eap_store::foam::append_review_entry(
            &foam_dir,
            event_name,
            item.name().trim(),
            circle.penname().trim(),
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(entry.file_path)
    }

    /// 感想フォルダを `desktop.config.json` へ保存する（未知キーは保持される）。
    pub fn save_foam_dir(&mut self, foam_dir: &str) -> Result<()> {
        let value = foam_dir.trim();
        if !value.is_empty() {
            ensure!(
                Path::new(value).is_dir(),
                "感想フォルダが見つかりません: {value}"
            );
        }
        let mut config = self.desktop_config.clone();
        config.foam_dir = value.to_string();
        eap_store::config_store::save_desktop_config(&self.desktop_config_path, &config)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.desktop_config = config;
        Ok(())
    }

    // ---- プロバイダー API のモデル一覧 ----

    /// モデル一覧の取得を、明示操作 1 回につき 1 回だけ始める。実行中は何もしない（`false`）。
    pub fn start_catalog_fetch(&mut self) -> bool {
        if !self.extras.catalog_slot.begin() {
            return false;
        }
        self.extras.catalog = CatalogState::Running;
        let slot = self.extras.catalog_slot.clone();
        let root = self.root.path().to_path_buf();
        let python = PathBuf::from(&self.desktop_config.python_exe);
        std::thread::spawn(move || {
            slot.finish(fetch_model_catalog(&root, &root, &python).map_err(|e| format!("{e}")));
        });
        true
    }

    /// 完了した結果を取り込む。取り込んだら `true`。
    pub fn poll_catalog(&mut self) -> bool {
        let Some(outcome) = self.extras.catalog_slot.take() else {
            return false;
        };
        self.extras.catalog = match outcome {
            Ok(catalog) => CatalogState::Done(Box::new(catalog)),
            Err(reason) => CatalogState::Failed(reason),
        };
        true
    }

    /// 取得済みの一覧のうち、設定の provider（`api:openai` など）で選べるモデル。
    pub fn catalog_models(&self, provider: &str) -> Vec<CatalogModel> {
        match (&self.extras.catalog, catalog_provider(provider)) {
            (CatalogState::Done(catalog), Some(_)) => {
                catalog.models_for(provider).into_iter().cloned().collect()
            }
            _ => Vec::new(),
        }
    }

    // ---- 自己更新 ----

    fn release_exe() -> Result<PathBuf> {
        let exe = std::env::current_exe().context("実行ファイルの場所を取得できません")?;
        let is_release = exe.file_name().is_some_and(|name| {
            name.to_string_lossy()
                .eq_ignore_ascii_case(RELEASE_EXE_NAME)
        });
        ensure!(
            is_release,
            "自己更新は配布版（{RELEASE_EXE_NAME}）でだけ使えます。開発ビルドは更新しません"
        );
        Ok(exe)
    }

    /// 更新の確認（`latest.json` の取得 1 回）を始める。
    pub fn start_update_check(&mut self) -> bool {
        if !self.extras.update_slot.begin() {
            return false;
        }
        self.extras.update = UpdateState::Checking;
        let slot = self.extras.update_slot.clone();
        std::thread::spawn(move || {
            slot.finish(
                update::check(env!("CARGO_PKG_VERSION"))
                    .map(UpdateOutcome::Checked)
                    .map_err(|e| format!("{e}")),
            );
        });
        true
    }

    /// 見つかった更新を `<exe>.new` へ取得する。まだ適用はしない。
    pub fn start_update_download(&mut self) -> Result<bool> {
        let UpdateState::Checked(info) = &self.extras.update else {
            bail!("先に更新を確認してください");
        };
        ensure!(info.available, "新しい版はありません");
        let info = info.clone();
        let exe = Self::release_exe()?;
        update::validate_download_url(&info.url)?;
        if !self.extras.update_slot.begin() {
            return Ok(false);
        }
        self.extras.update = UpdateState::Downloading(info.clone());
        let slot = self.extras.update_slot.clone();
        std::thread::spawn(move || {
            slot.finish(
                update::download(&info.url, &exe)
                    .map(|_| UpdateOutcome::Downloaded(info))
                    .map_err(|e| format!("{e}")),
            );
        });
        Ok(true)
    }

    pub fn poll_update(&mut self) -> bool {
        let Some(outcome) = self.extras.update_slot.take() else {
            return false;
        };
        self.extras.update = match outcome {
            Ok(UpdateOutcome::Checked(info)) => UpdateState::Checked(info),
            Ok(UpdateOutcome::Downloaded(info)) => UpdateState::Ready(info),
            Err(reason) => UpdateState::Failed(reason),
        };
        true
    }

    /// 取得済みの更新を適用するスクリプトを起動する。成功したら、呼び出し側がすぐ終了すること。
    pub fn apply_update(&mut self) -> Result<()> {
        ensure!(
            matches!(self.extras.update, UpdateState::Ready(_)),
            "適用できる更新ファイルがありません"
        );
        update::apply(&Self::release_exe()?)
    }

    // ---- ジョブの起動口 ----

    fn relative_event_json(&self) -> Result<String> {
        let loaded = self
            .current_event
            .as_ref()
            .context("イベントが選択されていません")?;
        Ok(loaded
            .entry
            .json_path
            .strip_prefix(self.root.path())
            .unwrap_or(&loaded.entry.json_path)
            .to_string_lossy()
            .replace('\\', "/"))
    }

    /// サイト解析のプレビュー（HTML 取得と抽出のみ）を予約する。
    pub fn enqueue_site_preview(&mut self, url: &str) -> Result<i64> {
        let event_name = self
            .current_event
            .as_ref()
            .map(|loaded| loaded.document.event_name().trim().to_string())
            .unwrap_or_default();
        let payload = site_preview_payload(
            self.root.path(),
            url,
            &event_name,
            self.config_value().as_ref(),
        )?;
        self.enqueue_job(Kind::ParseSitePreview, payload, 1)
    }

    /// 直前のプレビューに、修正指示を付けた再解析を予約する。
    pub fn enqueue_reparse(&mut self, feedback: &str) -> Result<i64> {
        let preview = self
            .extras
            .preview
            .as_ref()
            .context("先にサイト解析のプレビューを実行してください")?;
        let payload = reparse_payload(
            self.root.path(),
            &preview.html_context,
            feedback,
            &Value::Array(preview.circles.clone()),
            self.config_value().as_ref(),
        )?;
        self.enqueue_job(Kind::ReparseWithFeedback, payload, 1)
    }

    /// 開いているイベントのマップ画像から、ピンの自動配置を予約する。保存済みの内容を基準に解析するので、
    /// 未保存の編集があるときは予約しない。
    pub fn enqueue_auto_place(&mut self, map_number: i64) -> Result<i64> {
        self.enqueue_map_placement(map_number, false)
    }

    pub fn enqueue_map_placement(&mut self, map_number: i64, use_calibration: bool) -> Result<i64> {
        ensure!(
            !self.dirty,
            "未保存の変更があります。先に保存してください（自動配置は保存済みの内容を基準にします）"
        );
        let event_json = self.relative_event_json()?;
        let mut payload = auto_place_payload(
            self.root.path(),
            &event_json,
            map_number,
            self.config_value().as_ref(),
            &self.desktop_config.ocr_payload(),
        );
        payload["use_calibration"] = Value::Bool(use_calibration);
        self.enqueue_job(Kind::AutoPlaceMapPins, payload, 1)
    }

    /// Unlimited OCR の専用環境の診断（読み取りのみ）を予約する。
    pub fn enqueue_ocr_doctor(&mut self) -> Result<i64> {
        let payload = ocr_doctor_payload(self.root.path(), &self.desktop_config.ocr_payload());
        self.enqueue_job(Kind::UnlimitedOcrDoctor, payload, 1)
    }

    /// いま予約したジョブだけが待っているときに限り、ワーカーを始める（診断や下見を押してすぐ結果が出る）。
    /// ほかに待っているジョブがあるときは始めない（利用者が積んだ巡回などを勝手に動かさない）。
    pub fn start_worker_if_only_pending(&mut self, job_id: i64) -> Result<bool> {
        self.refresh_queue();
        let pending: Vec<i64> = self
            .queue_jobs
            .iter()
            .filter(|job| matches!(job.state.as_str(), "queued" | "retry"))
            .map(|job| job.id)
            .collect();
        if pending == [job_id] {
            self.start_queue_worker(1)
        } else {
            Ok(false)
        }
    }

    fn preview_path(&self) -> PathBuf {
        preview_path(self.root.path())
    }

    /// 保存済みのサイト解析プレビューを読み直す。
    pub fn reload_preview(&mut self) {
        self.extras.preview = SitePreview::load(&self.preview_path());
    }

    // ---- ジョブが書き換えたイベントの取り込み ----

    /// ジョブ（自動ピン配置・再処理など）が書いた `event.json` を、未保存の編集が無いときだけ読み直す。
    /// 選択中のサークル・頒布物・マップの位置は、まだ存在する限り保つ。
    pub fn refresh_current_event(&mut self) -> EventRefresh {
        let Some(current) = self.current_event.as_ref() else {
            return EventRefresh::Unchanged;
        };
        let entry = current.entry.clone();
        let known_sha = current.sha256.clone();
        let store = EventStore::new(self.root.events_dir());
        let Ok(loaded) = store.load(&entry) else {
            return EventRefresh::Unchanged;
        };
        if loaded.sha256 == known_sha {
            return EventRefresh::Unchanged;
        }
        if self.dirty {
            return EventRefresh::KeptUnsaved;
        }
        let circles = loaded.document.circles().len();
        self.map_slots = discover_maps(&loaded.entry.dir, &loaded.document);
        self.active_map_index = self
            .active_map_index
            .min(self.map_slots.len().saturating_sub(1));
        self.selected_circle_index = self.selected_circle_index.filter(|index| *index < circles);
        self.selected_item_index = None;
        self.current_event = Some(loaded);
        EventRefresh::Reloaded
    }
}

/// サイト解析プレビューの保存先。
pub fn preview_path(root: &Path) -> PathBuf {
    eap_store::DataRoot::new(root)
        .runtime_dir()
        .join("site_preview.json")
}

/// キューのジョブが成功したあと、プレビュー系の結果を保存する（ほかの種類は何もしない）。
/// 再解析は、保存済みのプレビューの URL・アダプターを引き継ぐ。
pub fn persist_job_result(
    root: &Path,
    kind: Kind,
    payload: &Value,
    response: &Value,
) -> Result<()> {
    if !matches!(kind, Kind::ParseSitePreview | Kind::ReparseWithFeedback) {
        return Ok(());
    }
    let path = preview_path(root);
    let previous = (kind == Kind::ReparseWithFeedback)
        .then(|| SitePreview::load(&path))
        .flatten();
    let url = payload["url"].as_str().unwrap_or_default();
    let preview = SitePreview::from_response(response, url, previous.as_ref())?;
    preview.save(&path)
}

/// ファイルを既定のアプリで開く（コンソール窓は開かない）。
pub fn open_in_default_app(path: &Path) -> Result<()> {
    ensure!(
        path.is_file(),
        "ファイルが見つかりません: {}",
        path.display()
    );
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(path)
            .creation_flags(0x0800_0000)
            .spawn()
            .context("既定のアプリを起動できません")?;
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .context("既定のアプリを起動できません")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn task_slot_runs_once_and_hands_over_one_result() {
        let slot: TaskSlot<u32> = TaskSlot::default();
        assert!(slot.begin());
        assert!(!slot.begin());
        assert!(slot.take().is_none());
        slot.finish(Ok(7));
        assert_eq!(slot.take(), Some(Ok(7)));
        assert!(slot.take().is_none());
        assert!(slot.begin());
    }

    #[test]
    fn viewer_steps_across_circles_skipping_empty_ones_without_wrapping() {
        // 旧版の `adjacentCatalogImage` と同じ規則。サークル 0: 2 枚、1: 0 枚、2: 1 枚。
        let counts = [2usize, 0, 1];
        let count = |index: usize| counts.get(index).copied().unwrap_or(0);
        let order = [0, 1, 2];
        assert_eq!(adjacent_image(&order, 0, 0, 1, count), Some((0, 1)));
        assert_eq!(
            adjacent_image(&order, 0, 1, 1, count),
            Some((2, 0)),
            "空を飛ばす"
        );
        assert_eq!(
            adjacent_image(&order, 2, 0, -1, count),
            Some((0, 1)),
            "逆は末尾から"
        );
        assert_eq!(adjacent_image(&order, 0, 1, -1, count), Some((0, 0)));
        assert_eq!(adjacent_image(&order, 0, 0, -1, count), None, "先頭");
        assert_eq!(adjacent_image(&order, 2, 0, 1, count), None, "末尾");
        assert_eq!(
            adjacent_image(&[], 0, 1, 1, count),
            None,
            "絞り込みで全部外れた"
        );
        assert_eq!(
            adjacent_image(&[1, 2], 0, 1, 1, count),
            None,
            "今のサークルが並びに無い"
        );
        assert_eq!(
            adjacent_image(&order, 0, 5, 1, count),
            None,
            "画像の添字が範囲外"
        );
        // 画面の並び（並べ替え後）に従う。
        assert_eq!(adjacent_image(&[2, 1, 0], 2, 0, 1, count), Some((0, 0)));
    }

    #[test]
    fn zoom_keeps_the_viewport_center_on_the_same_content() {
        // 表示 100x100、スクロール無し。2 倍にすると、中心（内容の 50,50）は 100,100 へ動くので、
        // その位置が中心に残るよう (-50,-50) へスクロールする。
        assert_eq!(
            anchored_offset((0.0, 0.0), (100.0, 100.0), 2.0),
            (-50.0, -50.0)
        );
        // すでに (-30,-10) にいて 2 倍: 中心は内容の (80,60) → (160,120) → オフセット (-110,-70)。
        assert_eq!(
            anchored_offset((-30.0, -10.0), (100.0, 100.0), 2.0),
            (-110.0, -70.0)
        );
        // 縮小して内容が表示より小さくなる側は 0（正の値にしない）。
        assert_eq!(
            anchored_offset((-10.0, 0.0), (100.0, 100.0), 0.1),
            (0.0, 0.0)
        );
        // 倍率が変わらなければ動かない。
        assert_eq!(
            anchored_offset((-30.0, -10.0), (100.0, 100.0), 1.0),
            (-30.0, -10.0)
        );
    }

    fn workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("events")).unwrap();
        dir
    }

    fn state_with_circles(dir: &Path, names: &[&str]) -> AppState {
        let mut state = AppState::load(dir.to_path_buf());
        state
            .create_new_event("即売会", "2026-12-30", "東京", "https://example.com")
            .unwrap();
        for (i, name) in names.iter().enumerate() {
            state
                .add_circle(name, &format!("作家{i}"), &format!("A-{i:02}"))
                .unwrap();
        }
        state
    }

    #[test]
    fn favorites_and_genres_are_saved_to_circle_master_with_a_backup_and_other_entries_kept() {
        let dir = workspace();
        fs::write(
            dir.path().join("circle_master.json"),
            r#"{"circles":{"既存":{"penname":"","favorite":true,"genre":"漫画","default_cut":"0001.jpg"}}}"#,
        )
        .unwrap();
        let mut state = state_with_circles(dir.path(), &["青空文庫", "既存"]);
        state.ensure_circle_master();
        assert_eq!(
            state.circle_master_flags("既存", ""),
            (true, "漫画".to_string())
        );
        assert_eq!(
            state.circle_master_flags("青空文庫", "作家0"),
            (false, String::new())
        );

        // 付ける → 外す。保存済みの内容が変わる。
        assert!(state.toggle_circle_favorite(0).unwrap());
        assert!(state.circle_master_flags("青空文庫", "作家0").0);
        assert!(!state.toggle_circle_favorite(0).unwrap());
        assert!(!state.circle_master_flags("青空文庫", "作家0").0);
        // 既存エントリのお気に入りを外し、ジャンルを変える。標準カットなど他の項目は残る。
        assert!(!state.toggle_circle_favorite(1).unwrap());
        assert!(state.set_circle_genre(1, " 小説 ").unwrap());
        assert!(
            !state.set_circle_genre(1, "小説").unwrap(),
            "同じ値は書き込まない"
        );
        let saved: Value =
            serde_json::from_slice(&fs::read(dir.path().join("circle_master.json")).unwrap())
                .unwrap();
        assert_eq!(saved["circles"]["既存"]["favorite"], false);
        assert_eq!(saved["circles"]["既存"]["genre"], "小説");
        assert_eq!(saved["circles"]["既存"]["default_cut"], "0001.jpg");
        assert!(
            state.root.generation_backups_dir().is_dir(),
            "上書き前の世代を残す"
        );
        // 不正な入力は書かない。
        assert!(state.set_circle_genre(1, "a\nb").is_err());
        assert!(state.toggle_circle_favorite(9).is_err());
    }

    #[test]
    fn a_stale_copy_never_overwrites_a_change_made_elsewhere() {
        let dir = workspace();
        let mut state = state_with_circles(dir.path(), &["青空文庫"]);
        state.ensure_circle_master();
        // 別のプロセス（旧版など）が、写しを読んだあとにエントリを足した。
        fs::write(
            dir.path().join("circle_master.json"),
            r#"{"circles":{"他で足した":{"penname":"","favorite":true,"genre":"","default_cut":null}}}"#,
        )
        .unwrap();
        assert!(state.toggle_circle_favorite(0).unwrap());
        let saved: Value =
            serde_json::from_slice(&fs::read(dir.path().join("circle_master.json")).unwrap())
                .unwrap();
        assert_eq!(
            saved["circles"]["他で足した"]["favorite"], true,
            "読み直した最新へ足す"
        );
        assert_eq!(saved["circles"]["青空文庫"]["favorite"], true);
    }

    #[test]
    fn viewer_follows_the_circle_order_and_updates_the_selection() {
        let dir = workspace();
        let mut state = state_with_circles(dir.path(), &["A", "B", "C"]);
        let event_dir = state.current_event.as_ref().unwrap().entry.dir.clone();
        for (idx, files) in [(0usize, vec!["a1.png", "a2.png"]), (2, vec!["c1.png"])] {
            for file in &files {
                fs::write(event_dir.join(file), b"x").unwrap();
            }
            let doc = &mut state.current_event.as_mut().unwrap().document;
            let circle = doc.circles_mut().get_mut(idx).unwrap();
            circle.set("circle_cut_filename", json!(files[0]));
            circle.set(
                "item_images",
                json!(
                    files[1..]
                        .iter()
                        .map(|f| json!({"path": f}))
                        .collect::<Vec<_>>()
                ),
            );
        }
        assert!(state.open_circle_viewer_in(0, vec![0, 1, 2], 0));
        assert_eq!(state.viewer.as_ref().unwrap().circle(), Some(0));
        assert!(state.viewer_step(1));
        assert_eq!(state.viewer.as_ref().unwrap().current_index, 1);
        // 末尾の次は、画像の無い B を飛ばして C。一覧の選択も追従する。
        assert!(state.viewer_step(1));
        let viewer = state.viewer.as_ref().unwrap();
        assert_eq!(viewer.circle(), Some(2));
        assert!(viewer.title.starts_with("C ["));
        assert_eq!(viewer.images.len(), 1);
        assert_eq!(state.selected_circle_index, Some(2));
        // 末尾では動かない。戻ると A の最後の画像。
        assert!(!state.viewer_step(1));
        assert!(state.viewer_step(-1));
        let viewer = state.viewer.as_ref().unwrap();
        assert_eq!((viewer.circle(), viewer.current_index), (Some(0), 1));
        assert!(
            !state.open_circle_viewer_in(1, vec![0, 1, 2], 0),
            "画像が無ければ開かない"
        );
    }

    #[test]
    fn a_job_that_rewrites_the_open_event_is_picked_up_unless_there_are_unsaved_edits() {
        let dir = workspace();
        let mut state = state_with_circles(dir.path(), &["A", "B"]);
        state.save_current_event().unwrap();
        state.selected_circle_index = Some(1);
        assert_eq!(state.refresh_current_event(), EventRefresh::Unchanged);

        // ジョブが event.json を書き換えた。
        let path = state
            .current_event
            .as_ref()
            .unwrap()
            .entry
            .json_path
            .clone();
        let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        doc["circles"][1]["pin_x"] = json!(0.25);
        doc["circles"][1]["pin_y"] = json!(0.75);
        fs::write(&path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
        assert_eq!(state.refresh_current_event(), EventRefresh::Reloaded);
        assert_eq!(state.selected_circle_index, Some(1), "選択は保つ");
        assert!(state.selected_circle().unwrap().pin().is_some());

        // 未保存の編集があるときは、読み直して編集を失わない。
        assert!(state.toggle_circle_absent(0).is_some());
        assert!(state.dirty);
        doc["circles"][0]["memo"] = json!("外部で更新");
        fs::write(&path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
        assert_eq!(state.refresh_current_event(), EventRefresh::KeptUnsaved);
        assert!(state.dirty);
    }

    #[test]
    fn preview_results_are_persisted_and_a_reparse_inherits_the_source() {
        let dir = workspace();
        let root = dir.path();
        let first = json!({"status": "ok", "adapter_type": "GenericAdapter", "html_context": "<t/>",
            "circles": [{"name": "A", "space": "A-01"}]});
        persist_job_result(
            root,
            Kind::ParseSitePreview,
            &json!({"url": "https://example.com/e"}),
            &first,
        )
        .unwrap();
        let saved = SitePreview::load(&preview_path(root)).unwrap();
        assert_eq!(
            (
                saved.source_url.as_str(),
                saved.adapter.as_str(),
                saved.rounds
            ),
            ("https://example.com/e", "GenericAdapter", 0)
        );
        let again = json!({"status": "ok", "circles": [{"name": "A2"}, {"name": "B2"}], "html_context": ""});
        persist_job_result(
            root,
            Kind::ReparseWithFeedback,
            &json!({"feedback": "x"}),
            &again,
        )
        .unwrap();
        let saved = SitePreview::load(&preview_path(root)).unwrap();
        assert_eq!(
            (saved.source_url.as_str(), saved.rounds, saved.circles.len()),
            ("https://example.com/e", 1, 2)
        );
        // 空の結果は保存済みのプレビューを消さない。ほかの種類は何もしない。
        assert!(
            persist_job_result(
                root,
                Kind::ParseSitePreview,
                &json!({"url": "u"}),
                &json!({"status": "ok", "circles": []})
            )
            .is_err()
        );
        assert_eq!(
            SitePreview::load(&preview_path(root))
                .unwrap()
                .circles
                .len(),
            2
        );
        persist_job_result(root, Kind::Ping, &json!({}), &json!({})).unwrap();
    }

    #[test]
    fn job_launchers_build_bridge_payloads_and_refuse_unsafe_states() {
        let dir = workspace();
        let mut state = state_with_circles(dir.path(), &["A"]);
        // 未保存のあいだは自動配置を予約しない。
        assert!(state.dirty);
        assert!(
            state
                .enqueue_auto_place(1)
                .unwrap_err()
                .to_string()
                .contains("未保存")
        );
        state.save_current_event().unwrap();
        let id = state.enqueue_auto_place(2).unwrap();
        let place = state.queue_jobs.iter().find(|job| job.id == id).unwrap();
        assert_eq!(place.kind, "auto_place_map_pins");
        // 同じイベントの巡回・収集と同じ資源（event.json を更新するので同時には流さない）。
        assert!(
            place.resource.ends_with(
                &state
                    .current_event
                    .as_ref()
                    .unwrap()
                    .entry
                    .dir_name
                    .to_lowercase()
            )
        );

        // プレビューが無ければ再解析できない。URL の形が不正なら予約しない。
        assert!(
            state
                .enqueue_reparse("直して")
                .unwrap_err()
                .to_string()
                .contains("プレビュー")
        );
        assert!(state.enqueue_site_preview("example.com").is_err());
        let preview_id = state.enqueue_site_preview("https://example.com/e").unwrap();
        assert!(
            state
                .queue_jobs
                .iter()
                .any(|job| job.id == preview_id && job.kind == "parse_site_preview")
        );
        let doctor = state.enqueue_ocr_doctor().unwrap();
        assert!(
            state
                .queue_jobs
                .iter()
                .any(|job| job.id == doctor && job.kind == "unlimited_ocr_doctor")
        );

        // 他に待っているジョブがあるので、ワーカーは勝手に始めない。
        assert!(!state.start_worker_if_only_pending(doctor).unwrap());
        assert!(!state.worker_running.load(Ordering::SeqCst));
    }

    #[test]
    fn only_release_builds_may_update_themselves() {
        let dir = workspace();
        let mut state = AppState::load(dir.path().to_path_buf());
        // テストの実行ファイルは配布名ではないので、取得も適用もできない。
        state.extras.update = UpdateState::Checked(UpdateInfo {
            current: "0.1.54".into(),
            latest: "0.1.55".into(),
            url: format!("{}download/x/EventAutoPin.exe", update::DOWNLOAD_PREFIX),
            notes: String::new(),
            available: true,
        });
        assert!(
            state
                .start_update_download()
                .unwrap_err()
                .to_string()
                .contains("配布版")
        );
        assert!(state.apply_update().is_err());
        state.extras.update = UpdateState::Idle;
        assert!(
            state.start_update_download().is_err(),
            "確認してからでないと取得しない"
        );
        assert!(!state.extras.tasks_running());
    }

    #[test]
    fn catalog_models_come_only_from_a_finished_fetch_for_api_providers() {
        let dir = workspace();
        let mut state = AppState::load(dir.path().to_path_buf());
        assert!(state.catalog_models("api:openai").is_empty());
        let catalog = ModelCatalog::from_response(&json!({"models": [
            {"provider": "openai", "id": "gpt-5.6-luna", "availability": "available"},
            {"provider": "openai", "id": "old", "availability": "retired"}
        ]}))
        .unwrap();
        state.extras.catalog = CatalogState::Done(Box::new(catalog));
        let ids: Vec<String> = state
            .catalog_models("api:openai")
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, ["gpt-5.6-luna"]);
        assert!(state.catalog_models("cli:codex").is_empty());
        assert!(state.catalog_models("api:gemini").is_empty());
    }

    #[test]
    fn foam_reviews_need_a_configured_existing_folder_and_append_to_the_event_note() {
        let dir = workspace();
        let foam = tempfile::tempdir().unwrap();
        fs::write(foam.path().join("感想.md"), "# 感想\n").unwrap();
        let mut state = state_with_circles(dir.path(), &["青空文庫"]);
        state.add_item(0, "新刊セット", "1500", "新刊").unwrap();
        assert!(
            state
                .create_item_review(0, 0)
                .unwrap_err()
                .to_string()
                .contains("Foam")
        );
        assert!(state.save_foam_dir("missing-foam-dir-for-test").is_err());
        state.save_foam_dir(&foam.path().to_string_lossy()).unwrap();
        let reloaded = AppState::load(dir.path().to_path_buf());
        assert_eq!(
            reloaded.desktop_config.foam_dir,
            foam.path().to_string_lossy()
        );
        let note = state.create_item_review(0, 0).unwrap();
        let body = fs::read_to_string(&note).unwrap();
        assert!(body.contains("# 新刊セット\n作家0さん作"));
        assert!(body.contains("title: 即売会"));
        assert!(state.create_item_review(0, 5).is_err(), "頒布物が無い");
    }
}
