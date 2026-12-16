//! HTTP は端末との転送専用。PC の判断・保存はローカル API のみで行う。
use crate::archive::{self, MAX_UPLOAD, Stage};
use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, StatusCode as Code},
    routing::get,
};
use eap_core::{EventDocument, identity::sha256_hex};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::net::TcpListener;

const MODE: &str = "single-event-sync";
pub const UPLOAD_PORT: u16 = 18722;
pub const DOWNLOAD_PORT: u16 = 18721;
/// `Session::bind` で確保済みの 2 ポート。
pub struct Listeners {
    upload: std::net::TcpListener,
    download: std::net::TcpListener,
}
const TTL: Duration = Duration::from_secs(1200);
type Reply = Result<(Code, Json<Value>), Code>;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Send,
    Receive,
}
enum Phase {
    Waiting,
    Pending(String, Arc<Stage>),
    Ready(Bytes),
    Applied,
    Cancelled,
    Error,
}
/// QR に載せる同期対象。`name`・`date` は、端末側で UID 未設定のイベントを
/// 名前と開催日で紐づけるための照合情報（`shopping-app/lib/single-event-sync.ts` の
/// `resolveSingleEventSyncIdentity`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub uid: String,
    pub name: Option<String>,
    pub date: Option<String>,
}
/// QR に載せる名前の符号化後の上限（日本語で約 50 文字）。端末の `optionalPairingText` は
/// 512 コード単位までだが、それより長いと QR が高密度になり端末のカメラで読めなくなる。
/// 超える名前は載せない（UID が一致するイベントの同期には影響しない）。
const NAME_ENCODED_MAX: usize = 450;
impl Target {
    pub fn new(uid: impl Into<String>) -> Self {
        Self {
            uid: uid.into(),
            name: None,
            date: None,
        }
    }
    /// 名前は前後の空白を除き、端末が拒否する値（空・制御文字）や長すぎる値は載せない。
    /// 開催日は先頭 10 文字が `YYYY-MM-DD` のときだけ載せる。
    pub fn with_event(mut self, name: &str, date: &str) -> Self {
        let name = name.trim();
        self.name = (!name.is_empty()
            && !name.chars().any(|c| c.is_control())
            && query_encode(name).len() <= NAME_ENCODED_MAX)
            .then(|| name.to_owned());
        let head: String = date.trim().chars().take(10).collect();
        let b = head.as_bytes();
        self.date = (b.len() == 10
            && b.iter().enumerate().all(|(i, c)| {
                if matches!(i, 4 | 7) {
                    *c == b'-'
                } else {
                    c.is_ascii_digit()
                }
            }))
        .then_some(head);
        self
    }
    pub fn from_document(uid: impl Into<String>, document: &EventDocument) -> Self {
        Self::new(uid).with_event(document.event_name(), document.event_date())
    }
}
/// 英数字・`-_.~` 以外を `%XX` にする（`URLSearchParams` で元の文字列へ戻る）。
fn query_encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
pub struct Session {
    ip: Ipv4Addr,
    target: Target,
    upload: String,
    download: String,
    expires: Instant,
    scratch: PathBuf,
    phase: Mutex<Phase>,
    receiving: tokio::sync::Semaphore,
    direction: Direction,
}
fn token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}
fn local(ip: Ipv4Addr, peer: SocketAddr) -> bool {
    let SocketAddr::V4(peer) = peer else {
        return false;
    };
    (ip.is_loopback() && peer.ip().is_loopback())
        || (ip.is_private()
            && peer.ip().is_private()
            && ip.octets()[..3] == peer.ip().octets()[..3])
}
#[derive(Deserialize)]
struct Auth {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    target_uid: String,
    #[serde(default)]
    token: String,
}
impl Session {
    pub fn new(
        ip: Ipv4Addr,
        target: Target,
        direction: Direction,
        scratch: PathBuf,
    ) -> Result<Arc<Self>> {
        ensure!(ip.is_private() || ip.is_loopback());
        ensure!(archive::valid_uid(&target.uid));
        ensure!(scratch.is_dir());
        Ok(Arc::new(Self {
            ip,
            target,
            direction,
            scratch,
            upload: token(),
            download: token(),
            expires: Instant::now() + TTL,
            phase: Mutex::new(Phase::Waiting),
            receiving: tokio::sync::Semaphore::new(1),
        }))
    }
    pub fn qr(&self) -> String {
        let direction = match self.direction {
            Direction::Send => "send",
            Direction::Receive => "receive",
        };
        let mut url = format!(
            "http://{}:{UPLOAD_PORT}/upload?mode={MODE}&target_uid={}&token={}&direction={direction}",
            self.ip,
            query_encode(&self.target.uid),
            self.upload
        );
        for (key, value) in [
            ("target_name", &self.target.name),
            ("target_date", &self.target.date),
        ] {
            if let Some(value) = value {
                url.push_str(&format!("&{key}={}", query_encode(value)));
            }
        }
        url
    }
    pub fn target(&self) -> &Target {
        &self.target
    }
    pub fn direction(&self) -> Direction {
        self.direction
    }
    /// 有効期限までの残り時間（期限後は 0）。
    pub fn remaining(&self) -> Duration {
        self.expires.saturating_duration_since(Instant::now())
    }
    fn download_url(&self) -> String {
        format!(
            "http://{}:{DOWNLOAD_PORT}/mobile_export.zip?mode={MODE}&target_uid={}&token={}",
            self.ip, self.target.uid, self.download
        )
    }
    fn auth(&self, peer: SocketAddr, a: &Auth, secret: &str) -> Result<(), Code> {
        if !local(self.ip, peer) {
            return Err(Code::FORBIDDEN);
        }
        if Instant::now() >= self.expires {
            return Err(Code::GONE);
        }
        if a.mode != MODE
            || a.target_uid != self.target.uid
            || a.token.len() != secret.len()
            || a.token
                .bytes()
                .zip(secret.bytes())
                .fold(0u8, |v, (a, b)| v | (a ^ b))
                != 0
        {
            return Err(Code::UNAUTHORIZED);
        }
        Ok(())
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Phase>, Code> {
        self.phase.lock().map_err(|_| Code::INTERNAL_SERVER_ERROR)
    }
    fn response(&self, p: &Phase) -> (Code, Json<Value>) {
        let mut v = json!({"targetEventUid":self.target.uid,"target_uid":self.target.uid,"sessionId":sha256_hex(self.upload.as_bytes())});
        let state = match p {
            Phase::Waiting => "pending",
            Phase::Pending(id, _) => {
                v["uploadId"] = json!(id);
                "pending"
            }
            Phase::Ready(_) => {
                let url = self.download_url();
                v["source"] = json!("pc");
                v["downloadUrl"] = json!(url);
                v["download_url"] = json!(url);
                "pc-ready"
            }
            Phase::Applied => {
                v["source"] = json!("mobile");
                "mobile-applied"
            }
            Phase::Cancelled => {
                v["error"] = json!("同期を中止しました");
                "cancelled"
            }
            Phase::Error => {
                v["error"] = json!("同期を反映できません");
                "error"
            }
        };
        v["state"] = json!(state);
        v["status"] = json!(state);
        (
            if state == "pending" {
                Code::ACCEPTED
            } else {
                Code::OK
            },
            Json(v),
        )
    }
    pub fn pending(&self) -> Option<(String, Arc<Stage>)> {
        let p = self.lock().ok()?;
        if let Phase::Pending(id, stage) = &*p
            && Instant::now() < self.expires
        {
            return Some((id.clone(), stage.clone()));
        }
        None
    }
    pub fn status(&self) -> &'static str {
        let Ok(p) = self.lock() else {
            return "error";
        };
        if Instant::now() >= self.expires {
            return "expired";
        }
        match &*p {
            Phase::Waiting => "waiting",
            Phase::Pending(_, _) => "pending",
            Phase::Ready(_) => "pc-ready",
            Phase::Applied => "mobile-applied",
            Phase::Cancelled => "cancelled",
            Phase::Error => "error",
        }
    }
    pub fn cancel(&self) {
        if let Ok(mut p) = self.lock()
            && !matches!(*p, Phase::Applied | Phase::Error)
        {
            *p = Phase::Cancelled;
        }
    }
    /// 保存に成功した場合だけ mobile-applied を返す。競合したキャンセルは保存前に判定。
    pub fn apply(&self, id: &str, save: impl FnOnce(&Stage) -> Result<()>) -> Result<()> {
        ensure!(matches!(self.direction, Direction::Receive));
        let mut p = self
            .phase
            .lock()
            .map_err(|_| anyhow::anyhow!("同期状態エラー"))?;
        let Phase::Pending(current, stage) = &*p else {
            anyhow::bail!("受信待ち")
        };
        ensure!(current == id && Instant::now() < self.expires);
        let result = save(stage);
        *p = if result.is_ok() {
            Phase::Applied
        } else {
            Phase::Error
        };
        result
    }
    pub fn send(&self, id: &str, zip: Bytes) -> Result<()> {
        ensure!(matches!(self.direction, Direction::Send));
        archive::validate_outgoing(&zip, &self.target.uid)?;
        let mut p = self
            .phase
            .lock()
            .map_err(|_| anyhow::anyhow!("同期状態エラー"))?;
        ensure!(
            matches!(&*p,Phase::Pending(current,_) if current==id) && Instant::now() < self.expires
        );
        *p = Phase::Ready(zip);
        Ok(())
    }
    pub fn routers(self: &Arc<Self>) -> (Router, Router) {
        (
            Router::new()
                .route("/upload", get(poll).post(upload))
                .with_state(self.clone()),
            Router::new()
                .route("/mobile_export.zip", get(download))
                .with_state(self.clone()),
        )
    }
    /// 受信・状態確認（18722）と ZIP 配布（18721）のポートを確保する。使用中なら
    /// 呼び出し側へエラーを返すので、成功を表示する前に必ず呼ぶ。
    pub fn bind(&self) -> std::io::Result<Listeners> {
        let open = |port: u16| -> std::io::Result<std::net::TcpListener> {
            let listener = std::net::TcpListener::bind((self.ip, port)).map_err(|e| {
                std::io::Error::new(
                    e.kind(),
                    format!(
                        "{}:{port} を確保できません（他のアプリが使用中の可能性があります）: {e}",
                        self.ip
                    ),
                )
            })?;
            listener.set_nonblocking(true)?;
            Ok(listener)
        };
        Ok(Listeners {
            upload: open(UPLOAD_PORT)?,
            download: open(DOWNLOAD_PORT)?,
        })
    }
    pub async fn serve(self: Arc<Self>, listeners: Listeners) -> std::io::Result<()> {
        let up = TcpListener::from_std(listeners.upload)?;
        let down = TcpListener::from_std(listeners.download)?;
        let (a, b) = self.routers();
        tokio::select! {
        result=axum::serve(up,a.into_make_service_with_connect_info::<SocketAddr>())=>result,
        result=axum::serve(down,b.into_make_service_with_connect_info::<SocketAddr>())=>result,
        _=tokio::time::sleep_until(self.expires.into())=>Ok(())
        }
    }
}
async fn poll(
    State(s): State<Arc<Session>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(a): Query<Auth>,
) -> Reply {
    s.auth(peer, &a, &s.upload)?;
    Ok(s.response(&*s.lock()?))
}
async fn download(
    State(s): State<Arc<Session>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(a): Query<Auth>,
) -> Result<([(&'static str, &'static str); 1], Bytes), Code> {
    s.auth(peer, &a, &s.download)?;
    match &*s.lock()? {
        Phase::Ready(bytes) => Ok(([("content-type", "application/zip")], bytes.clone())),
        _ => Err(Code::NOT_FOUND),
    }
}
async fn upload(
    State(s): State<Arc<Session>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(a): Query<Auth>,
    headers: HeaderMap,
    body: Body,
) -> Reply {
    s.auth(peer, &a, &s.upload)?;
    let notification = headers
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|h| {
            h.split(';')
                .next()
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
        });
    if !notification && !matches!(*s.lock()?, Phase::Waiting) {
        return Err(Code::CONFLICT);
    }
    let _permit = if notification {
        None
    } else {
        Some(s.receiving.try_acquire().map_err(|_| Code::CONFLICT)?)
    };
    let bytes = to_bytes(body, if notification { 65536 } else { MAX_UPLOAD })
        .await
        .map_err(|_| Code::PAYLOAD_TOO_LARGE)?;
    if notification {
        let v: Value = serde_json::from_slice(&bytes).map_err(|_| Code::BAD_REQUEST)?;
        if v["mode"] != MODE || v.get("target_uid").unwrap_or(&v["targetEventUid"]) != &s.target.uid
        {
            return Err(Code::UNAUTHORIZED);
        }
        let state = v
            .get("state")
            .or(v.get("status"))
            .unwrap_or(&v["result"])
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mut p = s.lock()?;
        s.auth(peer, &a, &s.upload)?;
        *p = match state.as_str() {
            "mobile-applied" | "mobile_complete" | "mobile-complete" | "applied" => {
                if !matches!(*p, Phase::Ready(_) | Phase::Applied) {
                    return Err(Code::CONFLICT);
                }
                Phase::Applied
            }
            "cancelled" | "canceled" => {
                if matches!(*p, Phase::Applied | Phase::Error) {
                    return Err(Code::CONFLICT);
                }
                Phase::Cancelled
            }
            _ => return Err(Code::BAD_REQUEST),
        };
        return Ok(s.response(&p));
    }
    let state = s.clone();
    let stage = tokio::task::spawn_blocking(move || {
        archive::stage(&bytes, &state.target.uid, &state.scratch)
    })
    .await
    .map_err(|_| Code::INTERNAL_SERVER_ERROR)?
    .map_err(|_| Code::BAD_REQUEST)?;
    let mut p = s.lock()?;
    s.auth(peer, &a, &s.upload)?;
    if !matches!(*p, Phase::Waiting) {
        return Err(Code::CONFLICT);
    }
    let id = uuid::Uuid::new_v4().to_string();
    *p = Phase::Pending(id, Arc::new(stage));
    Ok(s.response(&p))
}

/// 旧画面専用。比較同期のルーターとは同時に公開しない。
/// GUI が取り込みを確定してから応答する。
pub struct LegacyUpload {
    pub id: String,
    pub stage: Stage,
    pub ack: tokio::sync::oneshot::Sender<bool>,
}
pub fn legacy_router(
    ip: Ipv4Addr,
    scratch: PathBuf,
    tx: tokio::sync::mpsc::Sender<LegacyUpload>,
) -> Router {
    let gate = Arc::new(tokio::sync::Semaphore::new(1));
    let handler = move |ConnectInfo(peer): ConnectInfo<SocketAddr>,
                        uri: axum::http::Uri,
                        body: Body| async move {
        if !local(ip, peer) {
            return Err(Code::FORBIDDEN);
        }
        if uri.query().is_some() {
            return Err(Code::UNAUTHORIZED);
        }
        let _permit = gate.try_acquire_owned().map_err(|_| Code::CONFLICT)?;
        let zip = to_bytes(body, MAX_UPLOAD)
            .await
            .map_err(|_| Code::PAYLOAD_TOO_LARGE)?;
        let stage = tokio::task::spawn_blocking(move || archive::stage_legacy(&zip, &scratch))
            .await
            .map_err(|_| Code::INTERNAL_SERVER_ERROR)?
            .map_err(|_| Code::BAD_REQUEST)?;
        let (ack, rx) = tokio::sync::oneshot::channel();
        let id = uuid::Uuid::new_v4().to_string();
        tx.try_send(LegacyUpload {
            id: id.clone(),
            stage,
            ack,
        })
        .map_err(|_| Code::CONFLICT)?;
        let response = tokio::time::timeout(Duration::from_secs(120), rx).await;
        let (status, v) = match response {
            Ok(Ok(true)) => (
                Code::OK,
                json!({"status":"ok","uploadId":id,"downloadUrl":null}),
            ),
            _ => (
                if response.is_err() {
                    Code::GATEWAY_TIMEOUT
                } else {
                    Code::INTERNAL_SERVER_ERROR
                },
                json!({"status":"error","uploadId":id,"error":"取り込み未完了"}),
            ),
        };
        Ok::<_, Code>((status, Json(v)))
    };
    Router::new().route("/upload", axum::routing::post(handler))
}
/// APK・一括同期 ZIP の明示的な配布用。ファイル名以外のパスは公開しない。
pub fn distribution(ip: Ipv4Addr, name: &str, content: Bytes) -> Result<Router> {
    ensure!(
        name.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    );
    let mime = if name.ends_with(".apk") {
        "application/vnd.android.package-archive"
    } else {
        ensure!(name.ends_with(".zip"));
        "application/zip"
    };
    Ok(Router::new().route(
        &format!("/{name}"),
        get(
            move |ConnectInfo(peer): ConnectInfo<SocketAddr>| async move {
                if !local(ip, peer) {
                    return Err(Code::FORBIDDEN);
                }
                Ok(([("content-type", mime)], content))
            },
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subnet_token_and_expiry() -> Result<()> {
        let ip = Ipv4Addr::new(192, 168, 1, 2);
        let tmp = tempfile::tempdir()?;
        let mut session = Session::new(ip, Target::new("ev1"), Direction::Send, tmp.path().into())?;
        let peer = SocketAddr::from(([192, 168, 1, 99], 123));
        let a = Auth {
            mode: MODE.into(),
            target_uid: "ev1".into(),
            token: session.upload.clone(),
        };
        assert!(session.auth(peer, &a, &session.upload).is_ok());
        for bad in [[192, 168, 2, 1], [127, 0, 0, 1], [8, 8, 8, 8]] {
            assert_eq!(
                session.auth(SocketAddr::from((bad, 123)), &a, &session.upload),
                Err(Code::FORBIDDEN)
            );
        }
        assert_eq!(
            session.auth(peer, &a, &session.download),
            Err(Code::UNAUTHORIZED)
        );
        Arc::get_mut(&mut session)
            .ok_or_else(|| anyhow::anyhow!("共有中"))?
            .expires = Instant::now();
        assert_eq!(session.auth(peer, &a, &session.upload), Err(Code::GONE));
        Ok(())
    }
}
