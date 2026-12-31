//! 単一イベントの Android 同期（`shopping-app/lib/single-event-sync.ts` と互換）の画面側の状態。
//!
//! - 開始時に `event_uid` を確定して `event.json` へ保存し、QR に UID・名前・開催日を載せる。
//! - ポートは開始時に実際に確保し、使用中ならその場でエラーにする（成功表示は確保後だけ）。
//! - 受信待機中は自動で状態を確認し、端末から届いたら反映前に差分を計算して見せる。
//! - PC のデータを書き換える・端末へ送るのは、利用者が差分を見て確定した後だけ。
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::theme::rgb;
use anyhow::{Context, Result, anyhow, bail, ensure};
use eap_pipeline::archive::Stage;
use eap_pipeline::diff::SyncDiff;
use eap_pipeline::publish::{Preview, assign_event_uid};
use eap_pipeline::sync::{Direction, Listeners, Session, Target};
use eap_store::DataRoot;
use eap_store::crawl_lock::CrawlLock;
use gpui::{Context as UiContext, IntoElement, canvas, fill, point, prelude::*, px, size};

use crate::app::EventAutoPinApp;
use crate::state::AppState;

// ---- QR ----

/// QR の行列。描画（GPUI）と読み取り検証（テスト）が同じ `is_dark` を使う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    width: usize,
    dark: Vec<bool>,
}

/// QR 規格が求める周囲の余白（モジュール数）。
pub const QUIET_ZONE: usize = 4;

impl QrMatrix {
    /// 画面に表示する QR なので、誤り訂正は最小（L）で密度を下げて端末のカメラで読みやすくする。
    pub fn encode(data: &str) -> Result<Self> {
        let code = qrcode::QrCode::with_error_correction_level(data.as_bytes(), qrcode::EcLevel::L)
            .map_err(|e| anyhow!("同期 QR を作れません（{} 文字）: {e}", data.len()))?;
        let width = code.width();
        let dark = code
            .to_colors()
            .into_iter()
            .map(|c| c == qrcode::Color::Dark)
            .collect();
        Ok(Self { width, dark })
    }
    pub fn width(&self) -> usize {
        self.width
    }
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        x < self.width && y < self.width && self.dark[y * self.width + x]
    }
    /// 余白を含めた 1 辺のモジュール数。
    pub fn modules_with_quiet_zone(&self) -> usize {
        self.width + 2 * QUIET_ZONE
    }
    /// 暗いモジュールの横の連なり `(x, y, 長さ)`。描画する矩形の数を減らす。
    pub fn dark_runs(&self) -> Vec<(usize, usize, usize)> {
        let mut runs = Vec::new();
        for y in 0..self.width {
            let mut x = 0;
            while x < self.width {
                if self.is_dark(x, y) {
                    let start = x;
                    while x < self.width && self.is_dark(x, y) {
                        x += 1;
                    }
                    runs.push((start, y, x - start));
                } else {
                    x += 1;
                }
            }
        }
        runs
    }
    /// 余白付き・白地の 8bit グレースケール画像（1 モジュール = `scale` px）。
    pub fn to_luma(&self, scale: usize) -> (usize, Vec<u8>) {
        let side = self.modules_with_quiet_zone() * scale;
        let mut pixels = vec![255u8; side * side];
        for (x, y, len) in self.dark_runs() {
            for py in 0..scale {
                let row = ((y + QUIET_ZONE) * scale + py) * side;
                let from = row + (x + QUIET_ZONE) * scale;
                pixels[from..from + len * scale].fill(0);
            }
        }
        (side, pixels)
    }
}

/// QR をネイティブ描画する（WebView・画像ファイルは使わない）。
pub fn qr_view(matrix: Arc<QrMatrix>) -> impl IntoElement {
    let modules = matrix.modules_with_quiet_zone();
    // 画面上で 1 辺が約 320px になるよう、整数 px のモジュールにして縁をにじませない。
    let scale = (320 / modules).clamp(3, 8) as f32;
    let side = px(modules as f32 * scale);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            window.paint_quad(fill(bounds, rgb(0xffffff)));
            for (x, y, len) in matrix.dark_runs() {
                let origin = point(
                    bounds.left() + px((x + QUIET_ZONE) as f32 * scale),
                    bounds.top() + px((y + QUIET_ZONE) as f32 * scale),
                );
                window.paint_quad(fill(
                    gpui::Bounds::new(origin, size(px(len as f32 * scale), px(scale))),
                    rgb(0x000000),
                ));
            }
        },
    )
    .w(side)
    .h(side)
    .flex_none()
}

// ---- 状態 ----

#[derive(Clone)]
pub struct SyncSessionHandle {
    pub session: Arc<Session>,
    pub direction: Direction,
    pub event_dir_name: String,
    pub event_uid: String,
    pub qr_url: String,
    pub qr: Arc<QrMatrix>,
    pub scratch_dir: PathBuf,
    /// 待受スレッドが途中で落ちたときの理由。
    server_error: Arc<Mutex<Option<String>>>,
    stop_tx: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
}

impl SyncSessionHandle {
    pub fn direction_label(&self) -> &'static str {
        match self.direction {
            Direction::Send => "PC → Android 送信",
            Direction::Receive => "Android → PC 受信",
        }
    }
    /// 同期を中止して待受を止める（反映済みのものは戻さない）。
    pub fn stop(&self) {
        self.session.cancel();
        self.release();
    }
    /// 待受（ポート）だけ解放する。
    fn release(&self) {
        if let Ok(mut guard) = self.stop_tx.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(());
        }
    }
}

/// 受信内容の差分と、反映用の確定前スナップショット。大きいので `PreviewState` では箱に入れる。
pub struct ReadyPreview {
    pub diff: SyncDiff,
    /// 確定時に PC への反映へ使う（送信では使わない）。
    pub preview: Option<Preview>,
}

pub enum PreviewState {
    /// 端末のデータを検証し、差分を計算している。
    Computing,
    /// 差分を確認できる。
    Ready(Box<ReadyPreview>),
    Failed(String),
    /// PC へ反映した。`backup` は反映前の内容の保存先。
    Applied {
        backup: PathBuf,
    },
}

pub struct SyncPreview {
    pub upload_id: String,
    pub state: PreviewState,
}

/// 同期画面の表示状態（ポーリングが更新する）。
pub struct SyncUi {
    /// 最後に観測した状態。期限切れ後に `Session::status` が変わっても、終了時点の値を見せる。
    pub status: &'static str,
    pub preview: Option<SyncPreview>,
    pub poll_active: bool,
    last_minute: u64,
}

impl Default for SyncUi {
    fn default() -> Self {
        Self {
            status: "waiting",
            preview: None,
            poll_active: false,
            last_minute: u64::MAX,
        }
    }
}

pub fn status_label(status: &str, direction: Direction) -> &'static str {
    match (status, direction) {
        ("waiting", Direction::Receive) => "端末からの送信を待っています",
        ("waiting", Direction::Send) => "端末が QR を読み取るのを待っています",
        ("pending", Direction::Receive) => "受信しました（差分を確認して反映してください）",
        ("pending", Direction::Send) => "端末の内容を受信しました（確認して送信してください）",
        ("pc-ready", _) => "PC の内容を用意しました（端末の取得を待っています）",
        ("mobile-applied", Direction::Receive) => "PC へ反映しました",
        ("mobile-applied", Direction::Send) => "端末が反映しました",
        ("cancelled", _) => "同期を中止しました",
        ("expired", _) => "有効期限が切れました",
        _ => "エラー（同期を反映できません）",
    }
}

fn is_terminal(status: &str) -> bool {
    matches!(status, "mobile-applied" | "cancelled" | "expired" | "error")
}

/// 差分を計算する依頼。重いハッシュ計算なので、画面スレッドの外で `build` する。
pub struct PreviewRequest {
    root: DataRoot,
    upload_id: String,
    stage: Arc<Stage>,
    direction: Direction,
}

impl PreviewRequest {
    pub fn build(self) -> (String, Result<(Preview, SyncDiff)>) {
        let result = Preview::new(&self.root, &self.stage).and_then(|preview| {
            let diff = match self.direction {
                Direction::Receive => preview.diff(&self.stage)?,
                Direction::Send => preview.diff_to_device(&self.stage)?,
            };
            Ok((preview, diff))
        });
        (self.upload_id, result)
    }
}

struct OpenedSession {
    session: Arc<Session>,
    listeners: Listeners,
    qr_url: String,
    qr: Arc<QrMatrix>,
    scratch_dir: PathBuf,
}

pub enum SyncStep {
    Idle,
    Stop,
    Preview(PreviewRequest),
}

impl AppState {
    /// 現在のイベントの同期を始める。ポートを実際に確保できたときだけ成功を返し、
    /// 確保できない・QR を作れない場合は `event.json` にも触れない。成功時は `event_uid` を
    /// 確定してルートへ保存してから待受を始める（既存の ID は変えない）。
    pub fn start_single_event_sync(&mut self, direction: Direction) -> Result<String> {
        ensure!(
            self.legacy_sync.is_none(),
            "旧 APK 用の受信セッションを閉じてから比較同期を開始してください"
        );
        self.stop_single_event_sync();
        ensure!(
            self.distribution_server.is_none(),
            "APK / ZIP の LAN 配布がポート {} を使用中です。配布を停止してから同期を開始してください",
            eap_pipeline::sync::DOWNLOAD_PORT
        );
        if self.dirty {
            self.save_current_event()?;
        }
        let loaded = self
            .current_event
            .as_mut()
            .context("同期するイベントを選択してください")?;
        let dir_name = loaded.entry.dir_name.clone();
        let original = loaded.document.clone();
        let (uid, changed) = assign_event_uid(&mut loaded.document, &dir_name)?;

        // 失敗したときはメモリ上の仮の UID を捨てる（待受・QR は下で作った時点で破棄される）。
        let opened = match self.open_session(direction, &uid) {
            Ok(opened) => opened,
            Err(e) => {
                self.restore_document(original);
                return Err(e);
            }
        };
        if changed {
            self.dirty = true;
            if let Err(e) = self.save_current_event() {
                self.restore_document(original);
                return Err(e.context("event_uid を event.json へ保存できませんでした"));
            }
        }

        let server_error = Arc::new(Mutex::new(None));
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        spawn_server(
            opened.session.clone(),
            opened.listeners,
            stop_rx,
            server_error.clone(),
        )?;
        let OpenedSession {
            session,
            qr_url,
            qr,
            scratch_dir,
            ..
        } = opened;
        self.sync_session = Some(SyncSessionHandle {
            session,
            direction,
            event_dir_name: dir_name,
            event_uid: uid,
            qr_url: qr_url.clone(),
            qr,
            scratch_dir,
            server_error,
            stop_tx: Arc::new(Mutex::new(Some(stop_tx))),
        });
        self.reset_sync_ui();
        Ok(qr_url)
    }

    /// セッションを作り、ポートを確保し、QR を作る。どれかが失敗すれば何も残らない。
    fn open_session(&self, direction: Direction, uid: &str) -> Result<OpenedSession> {
        let loaded = self.current_event.as_ref().context("イベント未選択")?;
        let target = Target::from_document(uid, &loaded.document);
        let scratch_dir = self.root.runtime_dir().join("sync_scratch");
        fs::create_dir_all(&scratch_dir)?;
        let session = Session::new(self.local_ip, target, direction, scratch_dir.clone())?;
        let listeners = session
            .bind()
            .map_err(|e| anyhow!("同期を開始できません: {e}"))?;
        let qr_url = session.qr();
        let qr = Arc::new(QrMatrix::encode(&qr_url)?);
        Ok(OpenedSession {
            session,
            listeners,
            qr_url,
            qr,
            scratch_dir,
        })
    }

    fn restore_document(&mut self, original: eap_core::EventDocument) {
        if let Some(loaded) = self.current_event.as_mut() {
            loaded.document = original;
        }
        self.dirty = false;
    }

    pub fn stop_single_event_sync(&mut self) {
        if let Some(handle) = self.sync_session.take() {
            handle.stop();
        }
        self.reset_sync_ui();
    }

    /// 表示状態を初期化する。自動確認（ポーリング）の動作中フラグは、動いているタスクを
    /// 二重に起動しないよう保つ。
    fn reset_sync_ui(&mut self) {
        self.sync_ui = SyncUi {
            poll_active: self.sync_ui.poll_active,
            ..SyncUi::default()
        };
    }

    /// ポーリング 1 回分。状態を取り込み、端末から届いていれば差分計算の依頼を返す。
    /// 画面を更新すべきか（状態・差分・残り分数の変化）は `changed` で返す。
    pub fn sync_tick(&mut self) -> (SyncStep, bool) {
        let Some(handle) = self.sync_session.clone() else {
            return (SyncStep::Stop, false);
        };
        let mut changed = false;
        let status = handle.session.status();
        if status != self.sync_ui.status {
            self.sync_ui.status = status;
            changed = true;
        }
        let minute = handle.session.remaining().as_secs().div_ceil(60);
        if minute != self.sync_ui.last_minute {
            self.sync_ui.last_minute = minute;
            changed = true;
        }
        if let Some(error) = handle.server_error.lock().ok().and_then(|mut g| g.take()) {
            self.set_error(format!("同期サーバーが停止しました: {error}"));
            handle.stop();
            self.sync_ui.status = "error";
            return (SyncStep::Stop, true);
        }
        if is_terminal(status) {
            match status {
                "expired" => {
                    self.set_error("同期の有効期限（20分）が切れました。もう一度開始してください")
                }
                "error" => self.set_error("同期を反映できませんでした。もう一度開始してください"),
                _ => {}
            }
            // 端末へ確定結果を返せるよう、待受は期限または明示的な終了まで保つ。
            if status == "expired" {
                handle.release();
            }
            return (SyncStep::Stop, true);
        }
        if let Some((upload_id, stage)) = handle.session.pending() {
            let known = self
                .sync_ui
                .preview
                .as_ref()
                .is_some_and(|p| p.upload_id == upload_id);
            if !known {
                self.sync_ui.preview = Some(SyncPreview {
                    upload_id: upload_id.clone(),
                    state: PreviewState::Computing,
                });
                return (
                    SyncStep::Preview(PreviewRequest {
                        root: self.root.clone(),
                        upload_id,
                        stage,
                        direction: handle.direction,
                    }),
                    true,
                );
            }
        }
        (SyncStep::Idle, changed)
    }

    /// 背景で計算した差分を取り込む。セッションが替わっていれば捨てる。
    pub fn finish_sync_preview(&mut self, built: (String, Result<(Preview, SyncDiff)>)) {
        let (upload_id, result) = built;
        let Some(current) = self.sync_ui.preview.as_mut() else {
            return;
        };
        if current.upload_id != upload_id {
            return;
        }
        current.state = match result {
            Ok((preview, diff)) => PreviewState::Ready(Box::new(ReadyPreview {
                diff,
                preview: Some(preview),
            })),
            Err(e) => PreviewState::Failed(format!("{e:#}")),
        };
    }

    /// 利用者が差分を確認して確定したあとの処理。受信なら PC へ反映し、送信なら端末へ渡す。
    pub fn confirm_sync(&mut self) -> Result<String> {
        let handle = self
            .sync_session
            .clone()
            .context("同期セッションが起動していません")?;
        let Some((upload_id, _)) = handle.session.pending() else {
            bail!(
                "端末からのデータがありません（{}）",
                status_label(handle.session.status(), handle.direction)
            );
        };
        let Some(SyncPreview {
            upload_id: shown,
            state: PreviewState::Ready(ready),
        }) = self.sync_ui.preview.as_ref()
        else {
            bail!("差分の確認が終わっていません。表示されるまでお待ちください");
        };
        ensure!(
            *shown == upload_id,
            "別の受信内容です。差分を確認してください"
        );
        match handle.direction {
            Direction::Send => {
                ensure!(
                    !self.dirty,
                    "未保存の編集があります。同期を開始し直してください"
                );
                let selected = self
                    .current_event
                    .as_ref()
                    .context("イベントが選択されていません")?;
                ensure!(
                    selected.entry.dir_name == handle.event_dir_name,
                    "同期とは別のイベントが選択されています"
                );
                let _lock = CrawlLock::acquire_at_existing_parent(&selected.entry.dir)?;
                ready
                    .preview
                    .as_ref()
                    .context("差分を確認できません")?
                    .ensure_current(&self.root)?;
                let zip_path = self.export_current_event_zip(false)?;
                let bytes = fs::read(&zip_path)?;
                let Some(SyncPreview {
                    state: PreviewState::Ready(ready),
                    ..
                }) = self.sync_ui.preview.as_ref()
                else {
                    bail!("差分を確認できません");
                };
                ready
                    .preview
                    .as_ref()
                    .context("差分を確認できません")?
                    .ensure_current(&self.root)?;
                handle.session.send(&upload_id, bytes.into())?;
                Ok("PC の内容を端末へ渡す準備ができました。端末が取得すると完了します".into())
            }
            Direction::Receive => {
                ensure!(
                    !self.dirty,
                    "未保存の編集があります。保存してから反映してください（反映すると編集中の内容は失われます）"
                );
                let Some(SyncPreview {
                    state: PreviewState::Ready(ready),
                    ..
                }) = self.sync_ui.preview.as_mut()
                else {
                    bail!("差分の確認が終わっていません");
                };
                let preview = ready
                    .preview
                    .take()
                    .context("この受信内容はすでに処理しました")?;
                let root = self.root.clone();
                let mut backup = None;
                handle.session.apply(&upload_id, |stage| {
                    backup = Some(preview.publish(&root, stage)?);
                    Ok(())
                })?;
                let backup = backup.context("反映結果を取得できません")?;
                self.reload_events();
                let _ = self.select_event_by_dir(&handle.event_dir_name);
                let message = format!(
                    "受信内容を PC へ反映しました。反映前の内容は {} に保存してあります",
                    backup.display()
                );
                self.sync_ui.preview = Some(SyncPreview {
                    upload_id,
                    state: PreviewState::Applied { backup },
                });
                self.sync_ui.status = "mobile-applied";
                Ok(message)
            }
        }
    }
}

/// 待受を専用スレッドで動かす。ランタイムを作れない・途中で止まった理由は `server_error` へ残す。
fn spawn_server(
    session: Arc<Session>,
    listeners: Listeners,
    stop_rx: tokio::sync::oneshot::Receiver<()>,
    server_error: Arc<Mutex<Option<String>>>,
) -> Result<()> {
    std::thread::Builder::new()
        .name("eap-sync-server".into())
        .spawn(move || {
            let fail = |text: String| {
                if let Ok(mut slot) = server_error.lock() {
                    *slot = Some(text);
                }
            };
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(e) => return fail(format!("非同期ランタイムを作れません: {e}")),
            };
            runtime.block_on(async move {
                tokio::select! {
                    result = session.serve(listeners) => {
                        if let Err(e) = result {
                            fail(e.to_string());
                        }
                    }
                    _ = stop_rx => {}
                }
            });
        })
        .map(|_| ())
        .context("同期サーバーのスレッドを起動できません")
}

impl EventAutoPinApp {
    pub(crate) fn schedule_legacy_poll(&mut self, cx: &mut UiContext<Self>) {
        use crate::legacy_sync::LegacySyncStatus;

        if self.state.legacy_sync_poll_active {
            return;
        }
        self.state.legacy_sync_poll_active = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let active = this.update(cx, |app, cx| {
                    let active = app.state.legacy_sync.as_mut().is_some_and(|session| {
                        session.poll();
                        matches!(
                            session.status,
                            LegacySyncStatus::Waiting | LegacySyncStatus::Ready(_)
                        )
                    });
                    app.state.legacy_sync_poll_active = active;
                    cx.notify();
                    active
                });
                if active.ok() != Some(true) {
                    break;
                }
            }
        })
        .detach();
    }

    /// 同期の待機中、端末からの受信・状態変化を自動で確認する（500ms 間隔）。
    /// 終了状態（反映済み・中止・期限切れ・エラー）になったら止まる。
    pub fn schedule_sync_poll(&mut self, cx: &mut UiContext<Self>) {
        if self.state.sync_ui.poll_active {
            return;
        }
        self.state.sync_ui.poll_active = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let Ok(step) = this.update(cx, |app, cx| {
                    let (step, changed) = app.state.sync_tick();
                    if matches!(step, SyncStep::Stop) {
                        app.state.sync_ui.poll_active = false;
                    }
                    if changed {
                        cx.notify();
                    }
                    step
                }) else {
                    break;
                };
                match step {
                    SyncStep::Idle => {}
                    SyncStep::Stop => break,
                    SyncStep::Preview(request) => {
                        let built = cx
                            .background_executor()
                            .spawn(async move { request.build() })
                            .await;
                        let _ = this.update(cx, |app, cx| {
                            app.state.finish_sync_preview(built);
                            cx.notify();
                        });
                    }
                }
            }
        })
        .detach();
    }
}

/// 画面に出す差分の見出しと行（空の分類は出さない）。1 分類あたり `limit` 行まで。
pub fn diff_sections(diff: &SyncDiff, direction: Direction) -> Vec<(String, Vec<String>)> {
    let to_pc = direction == Direction::Receive;
    let heading = |pc: &str, device: &str| (if to_pc { pc } else { device }).to_string();
    let rows: [(String, &Vec<String>); 12] = [
        (
            heading("PC のイベント情報が変わる", "端末のイベント情報が変わる"),
            &diff.metadata,
        ),
        (
            heading("PC に追加されるサークル", "端末に追加されるサークル"),
            &diff.circles.added,
        ),
        (
            heading("PC で変更されるサークル", "端末で変更されるサークル"),
            &diff.circles.changed,
        ),
        (
            heading("PC から削除されるサークル", "端末から削除されるサークル"),
            &diff.circles.removed,
        ),
        (
            heading("PC に追加される頒布物", "端末に追加される頒布物"),
            &diff.items.added,
        ),
        (
            heading("PC で変更される頒布物", "端末で変更される頒布物"),
            &diff.items.changed,
        ),
        (
            heading("PC から削除される頒布物", "端末から削除される頒布物"),
            &diff.items.removed,
        ),
        ("購入状態の変更".into(), &diff.purchase),
        ("ピン・マップの変更".into(), &diff.map_pins),
        (
            heading("PC に追加される画像", "端末に追加される画像"),
            &diff.images.added,
        ),
        (
            heading("PC で変更される画像", "端末で変更される画像"),
            &diff.images.changed,
        ),
        (
            heading("PC から削除される画像", "端末から削除される画像"),
            &diff.images.removed,
        ),
    ];
    rows.into_iter()
        .filter(|(_, lines)| !lines.is_empty())
        .map(|(title, lines)| (title, lines.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matrix_of(url: &str) -> QrMatrix {
        QrMatrix::encode(url).unwrap_or_else(|e| panic!("{e}"))
    }

    /// `rqrr` で画面と同じ配置（余白・1 モジュール = scale px）から読み戻す。
    fn decode(matrix: &QrMatrix, scale: usize) -> Vec<String> {
        let (side, pixels) = matrix.to_luma(scale);
        let mut image =
            rqrr::PreparedImage::prepare_from_greyscale(side, side, |x, y| pixels[y * side + x]);
        image
            .detect_grids()
            .into_iter()
            .filter_map(|grid| grid.decode().ok().map(|(_, content)| content))
            .collect()
    }

    #[test]
    fn rendered_qr_decodes_back_to_the_pairing_url() {
        let tmp = tempfile::tempdir().unwrap();
        let target = Target::new("ev_0123456789abcdef")
            .with_event("夏のオンリー即売会 2026 ～新刊あり～", "2026-06-01");
        let session = Session::new(
            std::net::Ipv4Addr::new(192, 168, 1, 23),
            target,
            Direction::Receive,
            tmp.path().into(),
        )
        .unwrap();
        let url = session.qr();
        let matrix = matrix_of(&url);
        assert!(matrix.width() >= 21 && matrix.modules_with_quiet_zone() == matrix.width() + 8);
        for scale in [4, 6] {
            assert_eq!(decode(&matrix, scale), vec![url.clone()], "scale {scale}");
        }
        // 描画する矩形の合計は、暗いモジュールの数と一致する。
        let dark = (0..matrix.width())
            .flat_map(|y| (0..matrix.width()).map(move |x| (x, y)))
            .filter(|(x, y)| matrix.is_dark(*x, *y))
            .count();
        assert_eq!(matrix.dark_runs().iter().map(|r| r.2).sum::<usize>(), dark);
    }

    #[test]
    fn oversized_data_is_an_error_not_a_blank_qr() {
        assert!(QrMatrix::encode(&"x".repeat(4000)).is_err());
    }

    #[test]
    fn diff_sections_use_the_direction_of_the_change() {
        let diff = SyncDiff {
            circles: eap_pipeline::diff::Changes {
                added: vec!["A-01 新規".into()],
                ..Default::default()
            },
            purchase: vec!["A-01 新規: 追加購入状態 (1)".into()],
            ..Default::default()
        };
        let receive = diff_sections(&diff, Direction::Receive);
        assert_eq!(receive[0].0, "PC に追加されるサークル");
        assert_eq!(receive[1].0, "購入状態の変更");
        let send = diff_sections(&diff, Direction::Send);
        assert_eq!(send[0].0, "端末に追加されるサークル");
        assert!(diff_sections(&SyncDiff::default(), Direction::Receive).is_empty());
    }
}
