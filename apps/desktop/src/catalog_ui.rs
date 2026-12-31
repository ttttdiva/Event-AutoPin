//! 選択イベントのお品書き参照（画像はメモリだけ、同期はポインターのみ）。
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use eap_core::event::EventDocument;
use eap_core::identity::{catalog_event_uid, first_event_identifier};
use eap_pipeline::catalog_links::CatalogLinkStore;
use eap_pipeline::catalog_refs::{CatalogSession, CatalogSnapshot, collect, fetch_media};
use eap_pipeline::publish::assign_event_uid;
use gpui::Context;

use crate::app::EventAutoPinApp;
use crate::image_cache::{DecodedImage, decode_catalog_image};
use crate::mobile_sync::QrMatrix;

pub const PAGE_SIZE: usize = 12;
const THUMB_CAP: usize = 28;
const DETAIL_CAP: usize = 1;
pub const THUMB: &str = "thumbnail";
pub const DETAIL: &str = "content";

#[derive(Clone)]
pub enum CatalogImage {
    Ready(DecodedImage),
    Failed,
}

struct Pairing {
    session: Arc<CatalogSession>,
    qr: Arc<QrMatrix>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    live: Arc<AtomicBool>,
}

impl Drop for Pairing {
    fn drop(&mut self) {
        self.session.cancel();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

#[derive(Default)]
pub struct CatalogUi {
    event_uid: Option<String>,
    generation: u64,
    pub snapshot: Option<Arc<CatalogSnapshot>>,
    pub loading: bool,
    pub note: Option<String>,
    /// 自動スモーク確認用: 直近の参照取得の失敗理由（画面表示は note を使う）。
    pub last_error: Option<String>,
    pub list_page: usize,
    pub menu: Option<(String, gpui::Point<gpui::Pixels>, bool)>,
    pub refresh_timer: Option<gpui::Task<()>>,
    pub visible_images: usize,
    pub selection: Option<usize>,
    pub pending_open: bool,
    pub image_page: usize,
    pub zoom: f32,
    images: VecDeque<((String, &'static str), CatalogImage)>,
    in_flight: Option<(String, &'static str)>,
    fetch_busy: Arc<AtomicBool>,
    pairing: Option<Pairing>,
}

impl CatalogUi {
    pub fn reset(&mut self) {
        let generation = self.generation.wrapping_add(1);
        let fetch_busy = self.fetch_busy.clone();
        *self = Self {
            generation,
            fetch_busy,
            ..Self::default()
        };
    }

    pub fn stop_session(&mut self) {
        self.pairing = None;
    }

    pub fn qr(&self) -> Option<(Arc<QrMatrix>, u64)> {
        let info = self.pairing.as_ref()?;
        if !info.live.load(Ordering::Acquire) {
            return None;
        }
        let seconds = info.session.remaining().as_secs();
        (seconds > 0).then(|| (info.qr.clone(), seconds))
    }

    /// 自動スモーク確認用: 端末が読むペアリングURL（待受中だけ返す）。
    pub fn qr_url(&self) -> Option<String> {
        let info = self.pairing.as_ref()?;
        if !info.live.load(Ordering::Acquire) {
            return None;
        }
        (info.session.remaining().as_secs() > 0).then(|| info.session.qr())
    }

    pub fn select(&mut self, index: usize) {
        self.selection = Some(index);
        self.pending_open = true;
        self.image_page = 0;
        self.zoom = 1.0;
    }

    pub fn close_detail(&mut self) {
        self.selection = None;
        self.pending_open = false;
        self.image_page = 0;
        self.zoom = 1.0;
        self.images.retain(|((_, kind), _)| *kind != DETAIL);
    }

    fn snapshot_for_page(&self, id: &str) -> Option<Arc<CatalogSnapshot>> {
        let s = self.snapshot.as_ref()?;
        if Some(&s.event_uid) != self.event_uid.as_ref() {
            return None;
        }
        s.notices
            .iter()
            .any(|n| {
                matches!(n.state.as_str(), "ready" | "partial")
                    && n.pages.iter().any(|p| p.media_id == id)
            })
            .then(|| s.clone())
    }

    fn cached(&self, id: &str, kind: &'static str) -> Option<CatalogImage> {
        self.images
            .iter()
            .find(|((key, v), _)| key == id && *v == kind)
            .map(|(_, e)| e.clone())
    }

    /// 自動スモーク確認用: 指定画像の取得が確定しているか（成功・失敗のどちらでも true）。
    pub fn image_settled(&self, id: &str, kind: &'static str) -> bool {
        self.cached(id, kind).is_some()
    }

    /// 自動スモーク確認用: 読み込み済み画像の寸法（原本幅, 原本高, 表示幅, 表示高）。
    pub fn image_size(&self, id: &str, kind: &'static str) -> Option<(u32, u32, u32, u32)> {
        match self.cached(id, kind) {
            Some(CatalogImage::Ready(image)) => Some((
                image.orig_width,
                image.orig_height,
                image.decoded_width,
                image.decoded_height,
            )),
            _ => None,
        }
    }

    fn insert(&mut self, id: String, kind: &'static str, entry: CatalogImage) {
        self.images.retain(|((key, v), _)| key != &id || *v != kind);
        self.images.push_back(((id, kind), entry));
        let cap = if kind == THUMB {
            THUMB_CAP.max(self.visible_images)
        } else {
            DETAIL_CAP
        };
        while self.images.iter().filter(|((_, v), _)| *v == kind).count() > cap {
            if let Some(i) = self.images.iter().position(|((_, v), _)| *v == kind) {
                self.images.remove(i);
            }
        }
    }
}

impl EventAutoPinApp {
    fn current_catalog_uid(&self) -> Option<String> {
        self.state
            .current_event
            .as_ref()
            .map(|event| catalog_event_uid(&event.document.to_value(), &event.entry.dir_name))
    }

    /// 画面で使う UID と、48 の通知・モバイル同期・書き出しと同じ規則に揃えた文書。
    /// 明示の UID を持たないイベントにはフォルダー名から決まる同じ `ev_<16桁>` を
    /// メモリ上で付ける（event.json は書き換えないので同期時の値と必ず一致する）。
    fn catalog_document(&self) -> Option<(EventDocument, String)> {
        let event = self.state.current_event.as_ref()?;
        let uid = catalog_event_uid(&event.document.to_value(), &event.entry.dir_name);
        let mut document = event.document.clone();
        if first_event_identifier(&document.to_value()).is_none() {
            let _ = assign_event_uid(&mut document, &event.entry.dir_name);
        }
        Some((document, uid))
    }

    pub fn ensure_catalog_loaded(&mut self, cx: &mut Context<Self>) {
        let uid = self.current_catalog_uid();
        if self.catalog_ui.event_uid != uid {
            self.catalog_ui.reset();
            if uid.is_some() {
                self.refresh_catalog(cx);
            }
        }
    }

    pub fn refresh_catalog(&mut self, cx: &mut Context<Self>) {
        let Some((document, uid)) = self.catalog_document() else {
            return;
        };
        if self.catalog_ui.loading && self.catalog_ui.event_uid.as_ref() == Some(&uid) {
            return;
        }
        let monitor_root = PathBuf::from(&self.state.settings.event_monitor_saved);
        let links_path = self.state.root.catalog_links_json();
        // Keep this event's last exact snapshot visible during a metadata refresh.
        if self.catalog_ui.event_uid.as_ref() != Some(&uid) {
            self.catalog_ui.reset();
        } else {
            self.catalog_ui.stop_session();
            self.catalog_ui.generation = self.catalog_ui.generation.wrapping_add(1);
            self.catalog_ui.close_detail();
            self.catalog_ui.in_flight = None;
            self.catalog_ui.menu = None;
        }
        self.catalog_ui.event_uid = Some(uid.clone());
        self.catalog_ui.loading = true;
        self.catalog_ui.note = None;
        let generation = self.catalog_ui.generation;
        cx.spawn(async move |this, cx| {
            let expected_uid = uid.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    if monitor_root.as_os_str().is_empty() {
                        return Err(anyhow::anyhow!("EventMonitor の連携先が未設定です"));
                    }
                    // 手動の対応が壊れていても参照自体は表示する（その分は使わない）。
                    let links = CatalogLinkStore::new(&links_path)
                        .load()
                        .unwrap_or_default();
                    collect(&document, &expected_uid, &monitor_root, &links)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.catalog_ui.generation != generation
                    || app.current_catalog_uid().as_ref() != Some(&uid)
                {
                    return;
                }
                app.catalog_ui.loading = false;
                match result {
                    Ok(snapshot) if snapshot.event_uid == uid => {
                        app.catalog_ui.images.retain(|((id, _), image)| {
                            matches!(image, CatalogImage::Ready(_))
                                && snapshot
                                    .notices
                                    .iter()
                                    .any(|n| n.pages.iter().any(|p| &p.media_id == id))
                        });
                        app.catalog_ui.snapshot = Some(Arc::new(snapshot));
                        app.catalog_ui.list_page = 0;
                        app.catalog_ui.last_error = None;
                    }
                    Ok(_) => {
                        app.catalog_ui.last_error = Some("イベントUIDが一致しません".into());
                        app.catalog_ui.note =
                            Some("対象イベントが一致しません。参照を更新できません。".into())
                    }
                    Err(error) => {
                        app.catalog_ui.last_error = Some(error.to_string());
                        app.catalog_ui.note =
                            Some("参照先に接続できません。既存の参照を表示しています。".into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// 48 の通知に正しいイベントUIDが付かない投稿を、このイベントのサークルへ
    /// 手で関連付ける。48/100 の記録は変更せず、40 の確認情報だけを保存する。
    pub fn confirm_catalog_link(&mut self, post_id: &str, cx: &mut Context<Self>) {
        self.confirm_catalog_candidate(post_id, None, cx);
    }

    pub fn confirm_catalog_candidate(
        &mut self,
        post_id: &str,
        selected: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some((document, uid)) = self.catalog_document() else {
            return;
        };
        let Some(snapshot) = self.catalog_ui.snapshot.clone() else {
            return;
        };
        if snapshot.event_uid != uid {
            return;
        }
        let Some(notice) = snapshot.notices.iter().find(|n| n.post_id == post_id) else {
            return;
        };
        let key = selected.unwrap_or(&notice.circle_key);
        if notice.state != "unlinked" || key.is_empty() {
            self.catalog_ui.note =
                Some("この投稿は画面から関連付けできません。参照を更新してください。".into());
            cx.notify();
            return;
        }
        let (url, key, instance) = (
            notice.source_url.clone(),
            key.to_owned(),
            snapshot.source_instance().to_owned(),
        );
        let store = CatalogLinkStore::new(self.state.root.catalog_links_json());
        match store.confirm(&document, &uid, post_id, &url, &key, &instance) {
            Ok(_) => {
                self.refresh_catalog(cx);
                self.catalog_ui.note =
                    Some("このサークルに関連付けました。参照を更新しました。".into());
            }
            Err(error) => {
                self.catalog_ui.note = Some(format!("関連付けを保存できません: {error}"));
            }
        }
        cx.notify();
    }

    /// 手動の関連付けを外す。48/100 の記録には触れない。
    pub fn remove_catalog_link(&mut self, post_id: &str, cx: &mut Context<Self>) {
        let Some(event) = self.state.current_event.clone() else {
            return;
        };
        let uid = catalog_event_uid(&event.document.to_value(), &event.entry.dir_name);
        let store = CatalogLinkStore::new(self.state.root.catalog_links_json());
        match store.remove(&uid, post_id) {
            Ok(true) => {
                self.refresh_catalog(cx);
                self.catalog_ui.note = Some("関連付けを解除しました。".into());
            }
            Ok(false) => {
                self.catalog_ui.note = Some("解除する関連付けがありません。".into());
            }
            Err(error) => {
                self.catalog_ui.note = Some(format!("関連付けを解除できません: {error}"));
            }
        }
        cx.notify();
    }

    pub fn request_catalog_image(
        &mut self,
        id: &str,
        kind: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<CatalogImage> {
        // Only pages in the exact currently displayed snapshot can be retrieved;
        // the backend rechecks the current public roster and verification proof.
        let Some(snapshot) = self.catalog_ui.snapshot_for_page(id) else {
            return Some(CatalogImage::Failed);
        };
        if !matches!(kind, THUMB | DETAIL) {
            return Some(CatalogImage::Failed);
        }
        if let Some(cached) = self.catalog_ui.cached(id, kind) {
            return Some(cached);
        }
        if self.catalog_ui.in_flight.is_some()
            || self.catalog_ui.fetch_busy.swap(true, Ordering::AcqRel)
        {
            return None;
        }
        let id = id.to_owned();
        self.catalog_ui.in_flight = Some((id.clone(), kind));
        let generation = self.catalog_ui.generation;
        let fetch_busy = self.catalog_ui.fetch_busy.clone();
        cx.spawn(async move |this, cx| {
            let source_id = id.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .ok()?;
                    let (_, bytes) = runtime.block_on(async {
                        tokio::time::timeout(
                            Duration::from_secs(12),
                            fetch_media(&snapshot, &source_id, kind),
                        )
                        .await
                        .ok()?
                        .ok()
                    })?;
                    decode_catalog_image(&bytes, if kind == THUMB { 640 } else { 2400 }).ok()
                })
                .await;
            fetch_busy.store(false, Ordering::Release);
            let _ = this.update(cx, |app, cx| {
                if app.catalog_ui.generation != generation {
                    cx.notify();
                    return;
                }
                app.catalog_ui.in_flight = None;
                app.catalog_ui.insert(
                    id,
                    kind,
                    result.map_or(CatalogImage::Failed, CatalogImage::Ready),
                );
                cx.notify();
            });
        })
        .detach();
        None
    }

    pub fn start_catalog_pairing(&mut self, cx: &mut Context<Self>) {
        self.catalog_ui.stop_session();
        let Some(snapshot) = self.catalog_ui.snapshot.clone() else {
            return;
        };
        if self.current_catalog_uid().as_ref() != Some(&snapshot.event_uid)
            || self.catalog_ui.loading
        {
            return;
        }
        let result =
            (|| -> anyhow::Result<Pairing> {
                let session = CatalogSession::new(self.state.local_ip, (*snapshot).clone())?;
                let qr = Arc::new(QrMatrix::encode(&session.qr())?);
                let listener = session.bind()?;
                listener.set_nonblocking(true)?;
                let (tx, rx) = tokio::sync::oneshot::channel();
                let running = session.clone();
                let live = Arc::new(AtomicBool::new(true));
                let worker_live = live.clone();
                std::thread::Builder::new()
                    .name("catalog-refs-pairing".into())
                    .spawn(move || {
                        struct LiveGuard(Arc<AtomicBool>);
                        impl Drop for LiveGuard {
                            fn drop(&mut self) {
                                self.0.store(false, Ordering::Release);
                            }
                        }
                        let _guard = LiveGuard(worker_live);
                        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                        else {
                            running.cancel();
                            return;
                        };
                        runtime.block_on(async {
                            let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
                                running.cancel();
                                return;
                            };
                            let ttl = running.remaining();
                            let app = running
                                .router()
                                .into_make_service_with_connect_info::<std::net::SocketAddr>();
                            let _ = axum::serve(listener, app).with_graceful_shutdown(async move {
                        tokio::select! { _ = rx => {}, _ = tokio::time::sleep(ttl) => {} }
                    }).await;
                            running.cancel();
                        });
                    })?;
                Ok(Pairing {
                    session,
                    qr,
                    stop: Some(tx),
                    live,
                })
            })();
        match result {
            Ok(handle) => self.catalog_ui.pairing = Some(handle),
            Err(_) => {
                self.catalog_ui.note =
                    Some("スマホと接続できません。LAN接続を確認してください。".into())
            }
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if !this
                    .update(cx, |app, cx| {
                        if app.catalog_ui.qr().is_none() {
                            app.catalog_ui.stop_session();
                            cx.notify();
                            false
                        } else {
                            cx.notify();
                            true
                        }
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn open_catalog_source(&mut self, url: &str, cx: &mut Context<Self>) {
        if !valid_source_url(url) {
            return;
        }
        cx.open_url(url);
    }
}

fn valid_source_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    !rest.is_empty()
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
        && !rest.split('/').next().unwrap_or("").contains('@')
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_memory_and_reset() {
        let mut ui = CatalogUi::default();
        for i in 0..30 {
            ui.insert(i.to_string(), THUMB, CatalogImage::Failed);
        }
        assert_eq!(ui.images.len(), THUMB_CAP);
        ui.insert("a".into(), DETAIL, CatalogImage::Failed);
        ui.insert("b".into(), DETAIL, CatalogImage::Failed);
        assert_eq!(ui.images.len(), THUMB_CAP + DETAIL_CAP);
        let old = ui.generation;
        let busy = ui.fetch_busy.clone();
        busy.store(true, Ordering::Release);
        ui.reset();
        assert!(Arc::ptr_eq(&busy, &ui.fetch_busy));
        assert!(ui.fetch_busy.load(Ordering::Acquire));
        assert!(ui.images.is_empty());
        assert_ne!(old, ui.generation);
    }

    #[test]
    fn page_scope_and_failed_image_do_not_cross_event_uid() {
        let snapshot: CatalogSnapshot = serde_json::from_value(serde_json::json!({
            "schema_version":1,"event_uid":"event-a","as_of":"fixture",
            "notices":[{"platform":"x","post_id":"one","source_url":"https://x.com/a/status/1",
             "observed_at":"fixture","circle_key":"id:a","circle_name":"A","space":"A01",
             "state":"ready","expected_pages":1,"verified_pages":1,
             "pages":[{"slot":0,"media_id":"media-a"}]},
            {"platform":"x","post_id":"two","source_url":"https://x.com/b/status/2",
             "observed_at":"fixture","circle_key":"id:b","circle_name":"B","space":"B02",
             "state":"pending","expected_pages":1,"verified_pages":0,
             "pages":[{"slot":0,"media_id":"not-verified"}]}]
        }))
        .expect("pointer snapshot fixture");
        let mut ui = CatalogUi {
            event_uid: Some("event-a".into()),
            snapshot: Some(Arc::new(snapshot)),
            ..CatalogUi::default()
        };
        assert!(ui.snapshot_for_page("media-a").is_some());
        assert!(ui.snapshot_for_page("not-verified").is_none());
        ui.insert("media-a".into(), THUMB, CatalogImage::Failed);
        assert!(matches!(
            ui.cached("media-a", THUMB),
            Some(CatalogImage::Failed)
        ));
        assert!(ui.snapshot.is_some());
        ui.event_uid = Some("same-day-place-event-b".into());
        assert!(ui.snapshot_for_page("media-a").is_none());
        ui.reset();
        assert!(ui.snapshot.is_none());
        assert!(ui.cached("media-a", THUMB).is_none());
    }

    #[test]
    fn only_web_urls() {
        assert!(valid_source_url("https://x.com/example/status/123"));
        assert!(!valid_source_url("file:///test/image.png"));
        assert!(!valid_source_url("https://x.com\nfile:///abc"));
        assert!(!valid_source_url("https://user@x.com/abc"));
    }
}
