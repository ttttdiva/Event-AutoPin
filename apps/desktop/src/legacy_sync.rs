//! 旧Androidアプリの単方向アップロード。PCで選択済みのイベントだけを明示確定で反映する。
use std::{
    future::IntoFuture,
    net::{Ipv4Addr, SocketAddr, TcpListener},
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use eap_core::{EventDocument, history_search::Ymd, identity::first_event_identifier};
use eap_pipeline::{
    archive::valid_uid,
    diff::SyncDiff,
    publish::{Preview, locate},
    sync::{LegacyUpload, UPLOAD_PORT, legacy_router},
};
use eap_store::{DataRoot, events::EventStore};
use tokio::sync::oneshot;

use crate::mobile_sync::QrMatrix;

const RECEIVE_TTL: Duration = Duration::from_secs(120);
const RESPONSE_GRACE: Duration = Duration::from_secs(3);

pub struct LegacySync {
    pub qr_url: String,
    pub qr: Arc<QrMatrix>,
    pub event_dir_name: String,
    pub status: LegacySyncStatus,
    pub delivery_unconfirmed: bool,
    expires: Instant,
    root: DataRoot,
    updates: mpsc::Receiver<Result<LegacyReady>>,
    stop: Option<oneshot::Sender<()>>,
    _scratch: Arc<tempfile::TempDir>,
}

pub enum LegacySyncStatus {
    Waiting,
    Ready(Box<LegacyReady>),
    Applied(PathBuf),
    Failed(String),
    Expired,
}

pub struct LegacyReady {
    pub diff: SyncDiff,
    preview: Preview,
    upload: LegacyUpload,
}

impl LegacySync {
    pub fn start(
        root: &DataRoot,
        ip: Ipv4Addr,
        event_dir_name: &str,
        document: &EventDocument,
    ) -> Result<Self> {
        let target = LegacyTarget::new(root, event_dir_name, document)?;
        let listener = TcpListener::bind((ip, UPLOAD_PORT)).with_context(|| {
            format!("旧端末の受信を開始できません。{ip}:{UPLOAD_PORT} が使用中か確認してください")
        })?;
        listener.set_nonblocking(true)?;
        let qr_url = format!("http://{ip}:{UPLOAD_PORT}/upload");
        let qr = Arc::new(QrMatrix::encode(&qr_url)?);
        let runtime = root.runtime_dir();
        ensure!(
            runtime
                .canonicalize()?
                .starts_with(root.path().canonicalize()?),
            "同期の作業フォルダーがデータルート外です"
        );
        let scratch = Arc::new(
            tempfile::Builder::new()
                .prefix("legacy-sync-")
                .tempdir_in(runtime)?,
        );
        let expires = Instant::now() + RECEIVE_TTL;
        let (update_tx, updates) = mpsc::channel();
        let (stop, stop_rx) = oneshot::channel();
        let server = LegacyListener {
            listener,
            ip,
            target,
            root: root.clone(),
            scratch: scratch.clone(),
            expires,
        };
        std::thread::Builder::new()
            .name("eap-legacy-sync".into())
            .spawn(move || {
                // 終了時に、すでに起動したZIP検証の blocking タスクが領域を手放すまで保つ。
                let _scratch = server.scratch.clone();
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .context("旧端末用の受信サーバーを初期化できません")
                    .and_then(|runtime| runtime.block_on(server.serve(stop_rx, update_tx.clone())));
                if let Err(error) = result {
                    let _ = update_tx.send(Err(error));
                }
            })?;
        Ok(Self {
            qr_url,
            qr,
            event_dir_name: event_dir_name.to_owned(),
            status: LegacySyncStatus::Waiting,
            delivery_unconfirmed: false,
            expires,
            root: root.clone(),
            updates,
            stop: Some(stop),
            _scratch: scratch,
        })
    }

    pub fn remaining(&self) -> Duration {
        self.expires.saturating_duration_since(Instant::now())
    }

    pub fn poll(&mut self) -> bool {
        if matches!(
            self.status,
            LegacySyncStatus::Waiting | LegacySyncStatus::Ready(_)
        ) && self.remaining().is_zero()
        {
            self.status = LegacySyncStatus::Expired;
            self.stop_listening();
            return true;
        }
        if matches!(self.status, LegacySyncStatus::Ready(ref ready) if ready.upload.ack.is_closed())
        {
            self.status =
                LegacySyncStatus::Failed("端末との接続が終了しました。反映は中止されました".into());
            self.stop_listening();
            return true;
        }
        if !matches!(self.status, LegacySyncStatus::Waiting) {
            return false;
        }
        match self.updates.try_recv() {
            Ok(Ok(ready)) => self.status = LegacySyncStatus::Ready(Box::new(ready)),
            Ok(Err(error)) => {
                self.status = LegacySyncStatus::Failed(format!("{error:#}"));
                self.stop_listening();
            }
            Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => return false,
        }
        true
    }

    pub fn confirm(&mut self) -> Result<PathBuf> {
        self.poll();
        ensure!(
            matches!(self.status, LegacySyncStatus::Ready(_)),
            "旧端末からの受信を確認できません"
        );
        let LegacySyncStatus::Ready(ready) =
            std::mem::replace(&mut self.status, LegacySyncStatus::Waiting)
        else {
            return Err(anyhow!("旧端末からの受信を確認できません"));
        };
        let LegacyReady {
            preview, upload, ..
        } = *ready;
        let result = if upload.ack.is_closed() {
            Err(anyhow!("端末との接続が終了しました。反映は中止されました"))
        } else {
            preview.publish(&self.root, &upload.stage)
        };
        match &result {
            Ok(backup) => {
                self.delivery_unconfirmed = upload.ack.send(true).is_err();
                self.status = LegacySyncStatus::Applied(backup.clone());
            }
            Err(error) => {
                let _ = upload.ack.send(false);
                self.status = LegacySyncStatus::Failed(format!("{error:#}"));
            }
        }
        self.stop_listening();
        result
    }

    fn stop_listening(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

impl Drop for LegacySync {
    fn drop(&mut self) {
        self.stop_listening();
    }
}

struct LegacyTarget {
    uid: String,
    name: String,
    date: String,
    directory: PathBuf,
}

impl LegacyTarget {
    fn new(root: &DataRoot, event_dir_name: &str, document: &EventDocument) -> Result<Self> {
        let uid = first_event_identifier(&document.to_value())
            .filter(|uid| valid_uid(uid))
            .context("旧端末から受信するには、選択したイベントに有効な同期UIDが必要です")?;
        let directory = EventStore::new(root.events_dir())
            .entry(event_dir_name)?
            .dir;
        ensure!(
            locate(root, &uid)? == directory,
            "同期UIDのイベントと選択中のイベントが一致しません"
        );
        let name = document.event_name().trim().to_owned();
        ensure!(!name.is_empty(), "選択したイベントに名前がありません");
        Ok(Self {
            uid,
            name,
            date: document.event_date().trim().to_owned(),
            directory,
        })
    }

    fn prepare(&self, root: &DataRoot, upload: LegacyUpload) -> Result<LegacyReady> {
        let incoming = &upload.stage.event;
        ensure!(
            incoming.extra().str("event_uid") == Some(self.uid.as_str()),
            "端末のイベントUIDが選択したイベントと一致しません"
        );
        ensure!(
            incoming.event_name().trim() == self.name,
            "端末のイベント名が選択したイベントと一致しません"
        );
        let incoming_date = incoming.event_date().trim();
        let same_day = Ymd::parse_prefix(incoming_date)
            .is_some_and(|date| Some(date) == Ymd::parse_prefix(&self.date));
        ensure!(
            same_day || incoming_date == self.date,
            "端末の開催日が選択したイベントと一致しません"
        );
        ensure!(
            locate(root, &self.uid)? == self.directory,
            "PCの同期対象が変更されました"
        );
        let preview = Preview::new(root, &upload.stage)?;
        let diff = preview.diff(&upload.stage)?;
        Ok(LegacyReady {
            diff,
            preview,
            upload,
        })
    }
}

struct LegacyListener {
    listener: TcpListener,
    ip: Ipv4Addr,
    target: LegacyTarget,
    root: DataRoot,
    scratch: Arc<tempfile::TempDir>,
    expires: Instant,
}

impl LegacyListener {
    async fn serve(
        self,
        stop_rx: oneshot::Receiver<()>,
        updates: mpsc::Sender<Result<LegacyReady>>,
    ) -> Result<()> {
        let Self {
            listener,
            ip,
            target,
            root,
            scratch,
            expires,
        } = self;
        let (upload_tx, mut uploads) = tokio::sync::mpsc::channel(1);
        let listen = tokio::net::TcpListener::from_std(listener)?;
        let router = legacy_router(ip, scratch.path().to_path_buf(), upload_tx);
        let (shutdown, shutdown_rx) = oneshot::channel();
        let mut server = std::pin::pin!(
            axum::serve(
                listen,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .into_future()
        );
        let prepare = tokio::spawn(async move {
            if let Some(upload) = uploads.recv().await {
                let result = tokio::task::spawn_blocking(move || {
                    let _scratch = scratch;
                    target.prepare(&root, upload)
                })
                .await
                .context("旧端末の差分を準備できません")
                .and_then(|result| result);
                let _ = updates.send(result);
            }
        });
        let stop = async {
            tokio::select! {
                _ = stop_rx => {},
                _ = tokio::time::sleep_until(expires.into()) => {},
            }
        };
        let result = tokio::select! {
            result = &mut server => result,
            () = stop => {
                let _ = shutdown.send(());
                tokio::time::timeout(RESPONSE_GRACE, &mut server).await.unwrap_or(Ok(()))
            }
        };
        prepare.abort();
        result?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{Cursor, Write},
        path::Path,
    };

    use eap_pipeline::archive;
    use serde_json::json;

    use super::*;

    fn upload(scratch: &Path, uid: &str, name: &str) -> Result<LegacyUpload> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("event.json", zip::write::FileOptions::default())?;
        writer.write_all(&serde_json::to_vec(&json!({
            "event_uid": uid,
            "event": { "name": name, "date": "2026-12-01" },
            "circles": [{ "space": "A-01", "name": "Example", "checked": 1 }],
        }))?)?;
        let bytes = writer.finish()?.into_inner();
        let stage = archive::stage(&bytes, uid, scratch)?;
        let (ack, _) = oneshot::channel();
        Ok(LegacyUpload {
            id: "example".into(),
            stage,
            ack,
        })
    }

    #[test]
    fn legacy_preview_requires_matching_uid_and_event_before_allowing_publish() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = DataRoot::new(temp.path());
        let live = root.events_dir().join("live");
        fs::create_dir_all(&live)?;
        let before = json!({
            "event_uid": "ev1",
            "event": { "name": "Example", "date": "2026-12-01（火）" },
            "circles": [{ "space": "A-01", "name": "Example", "checked": 0 }],
        });
        fs::write(live.join("event.json"), serde_json::to_vec(&before)?)?;

        let document = EventDocument::from_value(before.clone())?;
        let target = LegacyTarget::new(&root, "live", &document)?;
        assert!(
            target
                .prepare(&root, upload(temp.path(), "other", "Example")?)
                .is_err()
        );
        assert!(
            target
                .prepare(&root, upload(temp.path(), "ev1", "別イベント")?)
                .is_err()
        );
        let ready = target.prepare(&root, upload(temp.path(), "ev1", "Example")?)?;
        assert_eq!(ready.diff.purchase.len(), 1);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(live.join("event.json"))?)?,
            before
        );
        Ok(())
    }
}
