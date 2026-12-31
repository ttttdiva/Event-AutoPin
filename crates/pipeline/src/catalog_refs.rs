//! Event menu pointers from existing 48/100 receipts. No image copies or event writes.
use crate::catalog_links::CatalogLinks;
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, Path as RoutePath, Query, State},
    http::{Response, StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use eap_core::{
    EventDocument,
    identity::{first_event_identifier, sha256_hex},
};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{Ipv4Addr, SocketAddr, TcpListener},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const CATALOG_PORT: u16 = 18723;
const MAX_NOTICES: usize = 500;
const MAX_PAGES: u32 = 50;
const MAX_MEDIA: usize = 32 * 1024 * 1024;
/// 未紐付け候補として提示する上限。判断材料であって閲覧対象ではない。
const MAX_UNLINKED_PER_CIRCLE: usize = 12;
const MAX_UNLINKED: usize = 150;
const MAX_HINT: usize = 240;
const MODE: &str = "catalog-refs";
const TTL: Duration = Duration::from_secs(1200);
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogPage {
    pub slot: u32,
    pub media_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogNotice {
    pub platform: String,
    pub post_id: String,
    pub source_url: String,
    pub observed_at: String,
    pub circle_key: String,
    pub circle_name: String,
    pub space: String,
    pub state: String,
    /// 100 側の受領状態（state が unlinked でも未登録と登録待ちを区別できるようにする）。
    /// unregistered / pending / partial / ready / conflict。不明は空。
    #[serde(default)]
    pub receipt: String,
    pub expected_pages: u32,
    pub verified_pages: u32,
    pub pages: Vec<CatalogPage>,
    /// 40 で手動確認した対応に基づく参照（48 の検証済み証跡ではない）。
    #[serde(default)]
    pub manual: bool,
    /// 未紐付け候補の判断材料（48 の記載と 100 の受領状況）。紐付け済みは空。
    #[serde(default)]
    pub hint: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogSnapshot {
    pub schema_version: u32,
    pub event_uid: String,
    pub as_of: String,
    pub notices: Vec<CatalogNotice>,
    #[serde(skip)]
    source_db: Option<PathBuf>,
    #[serde(skip)]
    source_instance: String,
}
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}
fn uuid(s: &str) -> bool {
    uuid::Uuid::parse_str(s).is_ok_and(|v| v.to_string() == s)
}
pub(crate) fn post(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|c| c.is_ascii_digit())
}
pub(crate) fn account_from_url(s: &str) -> Option<String> {
    let rest = s.strip_prefix("https://")?;
    let (domain, path) = rest.split_once('/')?;
    if !matches!(
        domain.to_ascii_lowercase().as_str(),
        "x.com" | "twitter.com" | "www.x.com" | "www.twitter.com"
    ) {
        return None;
    }
    let account = path.split(['/', '?', '#']).next()?;
    (!account.is_empty()
        && account.len() <= 15
        && account
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    .then(|| account.to_owned())
}
pub(crate) fn exact_source(url: &str, user: &str, id: &str) -> bool {
    account_from_url(url).is_some_and(|a| {
        a.eq_ignore_ascii_case(user)
            && ["x.com", "twitter.com", "www.x.com", "www.twitter.com"]
                .iter()
                .any(|host| {
                    url.trim_end_matches('/')
                        .eq_ignore_ascii_case(&format!("https://{host}/{a}/status/{id}"))
                })
    })
}
/// 元投稿のアカウントと一致するサークルだけを選択肢にする。
pub fn candidate_circles(
    document: &EventDocument,
    snapshot: &CatalogSnapshot,
    notice: &CatalogNotice,
) -> Vec<(String, String)> {
    document
        .circles()
        .iter()
        .filter_map(|circle| {
            let account = account_from_url(circle.text("twitter_url"))?;
            if !exact_source(&notice.source_url, &account, &notice.post_id)
                || circle.name().is_empty()
            {
                return None;
            }
            let key = circle_key(
                &snapshot.event_uid,
                &account,
                circle.name(),
                circle.hall(),
                circle.space(),
                circle.text("id"),
            );
            Some((
                key,
                format!("{} {}", circle.space(), circle.name())
                    .trim()
                    .to_owned(),
            ))
        })
        .collect()
}

/// イベントUID + サークル内容から作る対応キー。手動関連付けでも同じ式を使う。
pub(crate) fn circle_key(
    event_uid: &str,
    account: &str,
    name: &str,
    hall: &str,
    space: &str,
    explicit_id: &str,
) -> String {
    if explicit_id.is_empty() {
        sha256_hex(
            format!(
                "{}\0{}\0{}\0{}\0{}",
                event_uid,
                account.to_ascii_lowercase(),
                name,
                hall,
                space
            )
            .as_bytes(),
        )
    } else {
        format!("id:{explicit_id}")
    }
}
fn validated_db(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(750))?;
    db.pragma_update(None, "query_only", true)?;
    Ok(db)
}
/// Pull only indexed post/request identities. Unknown or conflicting proof never grants a page.
fn pages_for(
    work: &str,
    outbox: &Connection,
    atlas: &Connection,
    fallback_total: u32,
) -> Result<(u32, Vec<CatalogPage>, bool, bool)> {
    // 48 の outbox にこの投稿の投入が記録されているか（log-only も含む）。
    // 記録があれば「100 の登録待ち」、無ければ「100 に未登録」と区別する。
    let queued: i64 = outbox.query_row(
        "SELECT count(*) FROM mediaatlas_work_requests INDEXED BY atlas_request_work WHERE CASE WHEN json_valid(header) THEN json_extract(header,'$.work_id') END=?1",
        [work],
        |r| r.get(0),
    )?;
    let seen = queued > 0;
    let mut headers=outbox.prepare("SELECT id,header FROM mediaatlas_work_requests INDEXED BY atlas_request_work WHERE CASE WHEN json_valid(header) THEN json_extract(header,'$.work_id') END=?1 AND CASE WHEN json_valid(header) THEN json_extract(header,'$.platform') END='twitter' AND CASE WHEN json_valid(header) THEN json_extract(header,'$.is_log_only') END=0 AND CASE WHEN json_valid(header) THEN json_extract(header,'$.post_id') END=?1 LIMIT 3")?;
    let rows = headers
        .query_map([work], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut candidates = Vec::new();
    for (rid, raw) in rows {
        let h: Value = serde_json::from_str(&raw)?;
        if text(&h, "platform") == "twitter"
            && text(&h, "work_id") == work
            && text(&h, "post_id") == work
            && text(&h, "request_id") == rid
            && h.get("expected_pages")
                .and_then(Value::as_u64)
                .is_some_and(|n| n > 0 && n <= u64::from(MAX_PAGES))
        {
            candidates.push((rid, h));
        }
    }
    if candidates.len() != 1 {
        return Ok((fallback_total, Vec::new(), candidates.len() > 1, seen));
    }
    let (rid, h) = candidates.remove(0);
    let total = h["expected_pages"].as_u64().unwrap_or(0) as u32;
    if total != fallback_total {
        return Ok((fallback_total, Vec::new(), true, seen));
    }
    // The 100 request header must belong to this exact work/scope and expected page count.
    let mut header_stmt = atlas.prepare("SELECT header FROM producer48_requests WHERE id=?1")?;
    let mut header_rows = header_stmt.query([&rid])?;
    let Some(header_row) = header_rows.next()? else {
        return Ok((total, Vec::new(), false, seen));
    };
    let atlas_header: Value = serde_json::from_str(&header_row.get::<_, String>(0)?)?;
    if ![
        "request_id",
        "work_id",
        "post_id",
        "platform",
        "is_log_only",
        "expected_pages",
    ]
    .iter()
    .all(|k| atlas_header.get(*k) == h.get(*k))
    {
        return Ok((total, Vec::new(), true, seen));
    }
    // 100 ties each slot to its exact delivery ID/signature.
    let mut a=atlas.prepare("SELECT s.slot,s.delivery_id,r.result FROM producer48_request_slots s JOIN producer48_receipts r ON r.id=s.delivery_id AND r.signature=s.signature WHERE s.request_id=?1 ORDER BY s.slot")?;
    let receipt_rows = a
        .query_map([&rid], |r| {
            Ok((
                r.get::<_, u32>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut pages = BTreeMap::new();
    for (slot, did, raw) in receipt_rows {
        if slot >= total {
            return Ok((total, Vec::new(), true, seen));
        }
        let receipt: Value = serde_json::from_str(&raw)?;
        let mut stmt = outbox.prepare(
            "SELECT body,receipt FROM mediaatlas_outbox WHERE id=?1 AND status='verified'",
        )?;
        let mut local = stmt.query([&did])?;
        let Some(row) = local.next()? else {
            continue;
        };
        let body: Value = serde_json::from_str(&row.get::<_, String>(0)?)?;
        let local_receipt: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
        let manifest = &body["manifest"];
        let notice = &body["notice"];
        let media = text(&receipt, "media_id");
        // This consumer does not reinterpret older/legacy receipts as stage proof.
        let exact = text(&body, "delivery_id") == did
            && text(manifest, "request_id") == rid
            && text(manifest, "work_id") == work
            && text(manifest, "post_id") == work
            && text(manifest, "platform") == "twitter"
            && manifest["is_log_only"].as_bool() == Some(false)
            && notice["is_log_only"].as_bool() == Some(false)
            && text(notice, "platform") == "twitter"
            && text(notice, "work_id") == work
            && manifest["expected_pages"].as_u64() == Some(u64::from(total))
            && notice["slot"].as_u64() == Some(u64::from(slot))
            && receipt["contract_version"].as_u64() == Some(2)
            && text(&receipt, "delivery_id") == did
            && text(&receipt, "request_id") == rid
            && receipt["position"].as_u64() == Some(u64::from(slot))
            && receipt["managed_bytes_verified"].as_bool() == Some(true)
            && receipt["legacy_acknowledged"].as_bool() == Some(false)
            && local_receipt["managed_bytes_verified"].as_bool() == Some(true)
            && text(&local_receipt, "delivery_id") == did
            && text(&local_receipt, "request_id") == rid
            && local_receipt["position"].as_u64() == Some(u64::from(slot))
            && text(&local_receipt, "media_id") == media
            && uuid(media)
            && [
                "original_sha256",
                "derived_sha256",
                "original_size",
                "derived_size",
                "notification_id",
            ]
            .iter()
            .all(|k| {
                let Some(v) = receipt.get(*k) else {
                    return false;
                };
                local_receipt.get(*k) == Some(v) && notice.get(*k) == Some(v)
            })
            && ["original_sha256", "derived_sha256"].iter().all(|k| {
                let v = text(&receipt, k);
                v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())
            })
            && ["original_size", "derived_size"]
                .iter()
                .all(|k| receipt[*k].as_u64().is_some_and(|n| n > 0))
            && receipt["managed_store_id"]
                .as_str()
                .is_some_and(|v| !v.is_empty() && h["managed_store_id"].as_str() == Some(v))
            && local_receipt["managed_store_id"] == receipt["managed_store_id"]
            && matches!(
                text(&receipt, "stage"),
                "managed_preview_verified"
                    | "managed_original_verified"
                    | "previous_delivery_verified"
            )
            && matches!(
                text(&receipt, "original_custody"),
                "managed_verified" | "hf_receipt_registered"
            );
        if !exact {
            return Ok((total, Vec::new(), true, seen));
        }
        if pages
            .insert(
                slot,
                CatalogPage {
                    slot,
                    media_id: media.to_owned(),
                },
            )
            .is_some()
        {
            return Ok((total, Vec::new(), true, seen));
        }
    }
    Ok((total, pages.into_values().collect(), false, seen))
}
/// Derivable reference snapshot; never writes event.json, purchase state, or another app's database.
pub fn collect(
    document: &EventDocument,
    event_uid: &str,
    monitor_root: &Path,
    links: &CatalogLinks,
) -> Result<CatalogSnapshot> {
    ensure!(
        crate::archive::valid_uid(event_uid)
            && first_event_identifier(&document.to_value()).as_deref() == Some(event_uid),
        "イベントUIDが一致しません"
    );
    let data = monitor_root.join("data");
    let source = validated_db(&data.join("eventmonitor.db"))?;
    let outbox = validated_db(&data.join("mediaatlas_outbox.sqlite3"))?;
    let atlas_root = monitor_root
        .parent()
        .context("MediaAtlas の配置を確認してください")?
        .join("100_MediaAtlas");
    let atlas =
        validated_db(&atlas_root.join("desktop/.runtime/mediaatlas-state/catalog.sqlite3"))?;
    let mut snapshot = collect_from(document, event_uid, &source, &outbox, &atlas, links)?;
    snapshot.source_db = Some(data.join("eventmonitor.db"));
    Ok(snapshot)
}
/// 48 がイベントの証跡を残していない投稿の候補。閲覧対象ではなく、人の確認で
/// 関連付けるための判断材料。
struct UnlinkedCandidate {
    circle_key: String,
    circle_name: String,
    space: String,
    source_url: String,
    /// 同じ投稿が同じイベントの複数サークルに一致した（自動では決められない）。
    ambiguous: bool,
    observed_at: String,
    kind: String,
    day: String,
    located: String,
    reported_name: String,
    pages: u32,
    /// 自動で紐付かない理由（48 の記載とこのイベントの関係）。
    note: String,
}
/// 未紐付け候補の説明文。48 の記載と 100 の受領状況だけを材料にする。
fn candidate_hint(cand: &UnlinkedCandidate, event_name: &str, date: &str, receipt: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !cand.note.is_empty() {
        parts.push(cand.note.clone());
    }
    if !cand.kind.is_empty() && cand.kind != event_name {
        parts.push(format!("48の種別: {}", cand.kind));
    }
    if !cand.day.is_empty() && cand.day != date {
        parts.push(format!("48の日付: {}", cand.day));
    }
    if !cand.ambiguous {
        if !cand.located.is_empty() && cand.located != cand.space {
            parts.push(format!("48の配置: {}", cand.located));
        }
        if !cand.reported_name.is_empty() && cand.reported_name != cand.circle_name {
            parts.push(format!("48のサークル名: {}", cand.reported_name));
        }
    }
    parts.push(receipt.to_owned());
    let mut hint = parts.join(" · ");
    if hint.chars().count() > MAX_HINT {
        hint = hint.chars().take(MAX_HINT).collect();
    }
    hint
}
fn collect_from(
    document: &EventDocument,
    event_uid: &str,
    source: &Connection,
    outbox: &Connection,
    atlas: &Connection,
    links: &CatalogLinks,
) -> Result<CatalogSnapshot> {
    let mut snapshot = CatalogSnapshot {
        schema_version: 1,
        event_uid: event_uid.to_owned(),
        as_of: chrono::Utc::now().to_rfc3339(),
        notices: Vec::new(),
        source_db: None,
        source_instance: source.query_row(
            "SELECT instance_id FROM roster_meta WHERE singleton=1",
            [],
            |r| r.get(0),
        )?,
    };
    let event_name = document.event_name();
    let event_value = document.to_value();
    let event_url = text(&event_value["event"], "url");
    let date: String = document.event_date().chars().take(10).collect();
    let mut chosen: BTreeMap<String, (String, String, String, String, bool)> = BTreeMap::new();
    let mut linked: Vec<CatalogNotice> = Vec::new();
    let mut candidates: BTreeMap<String, UnlinkedCandidate> = BTreeMap::new();
    for c in document.circles() {
        let name = c.name();
        let space = c.space();
        let Some(account) = account_from_url(c.text("twitter_url")) else {
            continue;
        };
        let explicit = c.text("id");
        let key = circle_key(event_uid, &account, name, c.hall(), space, explicit);
        let mut unlinked_here = 0usize;
        let provenance = c.get("event_monitor_provenance").unwrap_or(&Value::Null);
        let known = text(provenance, "post_id");
        let mut q=source.prepare("SELECT id,username,tweet_url,coalesce(cast(tweet_date as text),''),coalesce(event_type,''),coalesce(event_date,''),coalesce(space_number,''),coalesce(circle_name,''),CASE WHEN json_valid(media_urls) THEN coalesce(json_array_length(media_urls),0) ELSE 0 END FROM event_tweets WHERE (username IN (?1,?2) OR id=?3) AND notification_status='sent' AND EXISTS(SELECT 1 FROM roster_accounts a WHERE a.platform='twitter' AND a.handle=event_tweets.username AND a.visibility='public' AND a.verified_at IS NOT NULL AND EXISTS(SELECT 1 FROM roster_bindings b WHERE b.account_id=a.id AND b.active=1)) ORDER BY tweet_date DESC LIMIT 100")?;
        // Use the existing exact username index (normalized X usernames in the producer).
        let rs = q.query_map(
            params![&account, account.to_ascii_lowercase(), known],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, u32>(8)?,
                ))
            },
        )?;
        for row in rs {
            let (pid, user, url, at, kind, day, located, reported_name, pages) = row?;
            if !post(&pid)
                || !exact_source(&url, &user, &pid)
                || !user.eq_ignore_ascii_case(&account)
                || pages == 0
                || pages > MAX_PAGES
            {
                continue;
            }
            // Python's persisted legacy event/circle ID hashes are scoped to exact source URL.
            // A generic detector event name/date is never enough to assert the chosen event UID.
            let same_uid = if text(provenance, "event_uid").is_empty() {
                !event_url.is_empty()
                    && text(provenance, "event_id")
                        == sha256_hex(format!("{event_name}\0{date}\0{event_url}").as_bytes())
            } else {
                text(provenance, "event_uid") == event_uid
            };
            let confirmed = known == pid
                && same_uid
                && text(provenance, "instance_id") == snapshot.source_instance
                && text(provenance, "circle_id")
                    == sha256_hex(format!("{name}\0{space}").as_bytes())
                && text(provenance, "source_url") == url
                && text(provenance, "event_name") == event_name
                && text(provenance, "event_date") == date
                && text(provenance, "circle_name") == name
                && text(provenance, "space") == space;
            // 40 の画面で人が確定した対応。48 の証跡と同じ厳しさで照合する。
            let manual = links.get(event_uid, &pid).is_some_and(|l| {
                l.circle_key == key
                    && l.circle_name == name
                    && l.space == space
                    && l.source_url == url
                    && l.roster_instance == snapshot.source_instance
            });
            let proven = confirmed || manual;
            // Do not assign generic event kinds or same-day/same-venue matches. Only exact named event+day+circle+space can qualify.
            let exact_new = !event_name.is_empty()
                && !space.is_empty()
                && !name.is_empty()
                && kind == event_name
                && day == date
                && located == space
                && reported_name == name;
            if !proven {
                // 48 がこのイベントの証跡を残していない投稿。同じサークルの投稿で、
                // 日付がこのイベントと矛盾しないものだけを未紐付け候補として残す。
                if chosen.contains_key(&pid) || !(day.is_empty() || day == date) {
                    continue;
                }
                // なぜ自動で紐付かないかを人が判断できる材料にする。
                let note = if same_uid {
                    if exact_new {
                        "48の通知の記載が一致しません"
                    } else {
                        ""
                    }
                } else if text(provenance, "event_uid").is_empty()
                    && text(provenance, "event_id").is_empty()
                {
                    "48の通知にイベントの記載がありません"
                } else {
                    "48の通知は別のイベントを指しています"
                };
                if !candidates.contains_key(&pid) {
                    if candidates.len() >= MAX_UNLINKED || unlinked_here >= MAX_UNLINKED_PER_CIRCLE
                    {
                        continue;
                    }
                    unlinked_here += 1;
                }
                let entry = candidates
                    .entry(pid.clone())
                    .or_insert_with(|| UnlinkedCandidate {
                        circle_key: key.clone(),
                        circle_name: name.to_owned(),
                        space: space.to_owned(),
                        source_url: url.clone(),
                        ambiguous: false,
                        observed_at: at.clone(),
                        kind: kind.clone(),
                        day: day.clone(),
                        located: located.clone(),
                        reported_name: reported_name.clone(),
                        pages,
                        note: note.to_owned(),
                    });
                if entry.circle_key != key {
                    entry.ambiguous = true;
                }
                continue;
            }
            if let Some(existing) = chosen.get_mut(&pid) {
                if existing.0 != key {
                    existing.4 = true;
                }
                continue;
            }
            chosen.insert(
                pid.clone(),
                (
                    key.clone(),
                    name.to_owned(),
                    space.to_owned(),
                    url.clone(),
                    false,
                ),
            );
            let (total, pages, conflict, queued) = pages_for(&pid, outbox, atlas, pages)?;
            let receipt = if conflict {
                "conflict"
            } else if pages.is_empty() {
                // 48 の投入記録が無い過去の投稿と、投入済みで 100 の受領を待つ投稿を
                // 混同しない。再投入はしない（重複保存・一括再取得を避ける）。
                if queued { "pending" } else { "unregistered" }
            } else if pages.len() == total as usize {
                "ready"
            } else {
                "partial"
            };
            let state = if conflict { "unavailable" } else { receipt };
            linked.push(CatalogNotice {
                platform: "twitter".into(),
                post_id: pid,
                source_url: url,
                observed_at: at,
                circle_key: key.clone(),
                circle_name: name.to_owned(),
                space: space.to_owned(),
                state: state.into(),
                receipt: receipt.into(),
                expected_pages: total,
                verified_pages: pages.len() as u32,
                pages,
                manual,
                hint: String::new(),
            });
            if linked.len() >= MAX_NOTICES {
                break;
            }
        }
        if linked.len() >= MAX_NOTICES {
            break;
        }
    }
    for n in &mut linked {
        if chosen.get(&n.post_id).is_some_and(|v| v.4) {
            n.state = "unavailable".into();
            n.pages.clear();
            n.verified_pages = 0;
            n.circle_key.clear();
            n.circle_name.clear();
            n.space.clear();
        }
    }
    // 未紐付け候補。48 の証跡が無い、または別イベントを指している投稿を、
    // 人の確認で関連付けられる形で残す。画像は持たない。
    let mut unlinked: Vec<CatalogNotice> = Vec::new();
    for (pid, cand) in candidates {
        if chosen.contains_key(&pid) || linked.len() + unlinked.len() >= MAX_NOTICES {
            continue;
        }
        let (total, pages, conflict, queued) = if cand.ambiguous {
            (cand.pages, Vec::new(), true, false)
        } else {
            pages_for(&pid, outbox, atlas, cand.pages)?
        };
        let receipt_code = if conflict {
            "conflict"
        } else if pages.is_empty() {
            if queued { "pending" } else { "unregistered" }
        } else if pages.len() == total as usize {
            "ready"
        } else {
            "partial"
        };
        let receipt = if conflict {
            "100の受領証が一致しません".to_owned()
        } else if queued && pages.is_empty() {
            // 投入記録はあるが受領証がまだ無い。未登録と混同しない。
            format!("100の登録待ち（受領 0/{}枚）", total)
        } else if queued {
            format!("100受領 {}/{}枚", pages.len(), total)
        } else {
            "100に未登録".to_owned()
        };
        let mut hint = candidate_hint(&cand, event_name, &date, &receipt);
        if cand.ambiguous {
            hint.push_str(" · 同じ投稿が複数のサークルに一致");
            hint = hint.chars().take(MAX_HINT).collect();
        }
        unlinked.push(CatalogNotice {
            platform: "twitter".into(),
            post_id: pid,
            source_url: cand.source_url,
            observed_at: cand.observed_at,
            circle_key: if cand.ambiguous {
                String::new()
            } else {
                cand.circle_key
            },
            circle_name: if cand.ambiguous {
                String::new()
            } else {
                cand.circle_name
            },
            space: if cand.ambiguous {
                String::new()
            } else {
                cand.space
            },
            state: "unlinked".into(),
            receipt: receipt_code.into(),
            expected_pages: total,
            verified_pages: 0,
            pages: Vec::new(),
            manual: false,
            hint,
        });
    }
    // 閲覧できる参照を先に、未紐付け候補を後に並べる。
    linked.sort_by(|a, b| {
        b.observed_at
            .cmp(&a.observed_at)
            .then_with(|| a.post_id.cmp(&b.post_id))
    });
    unlinked.sort_by(|a, b| {
        b.observed_at
            .cmp(&a.observed_at)
            .then_with(|| a.post_id.cmp(&b.post_id))
    });
    linked.extend(unlinked);
    snapshot.notices = linked;
    Ok(snapshot)
}
/// The only upstream is fixed local MediaAtlas. No redirects, arbitrary paths, or retained image bytes.
fn post_public(db: &Connection, post_id: &str, source_url: &str, instance: &str) -> Result<bool> {
    let n:i64=db.query_row("SELECT count(*) FROM event_tweets e JOIN roster_accounts a ON a.platform='twitter' AND a.handle=e.username WHERE e.id=?1 AND e.tweet_url=?2 AND e.notification_status='sent' AND a.visibility='public' AND a.verified_at IS NOT NULL AND EXISTS(SELECT 1 FROM roster_bindings b WHERE b.account_id=a.id AND b.active=1) AND EXISTS(SELECT 1 FROM roster_meta m WHERE m.singleton=1 AND m.instance_id=?3)",params![post_id,source_url,instance],|r|r.get(0))?;
    Ok(n == 1)
}
impl CatalogSnapshot {
    /// 48 のどの登録環境（roster instance）から照合したか。手動の関連付けは
    /// この instance を証跡として保存する。
    pub fn source_instance(&self) -> &str {
        &self.source_instance
    }
    fn source(&self) -> Result<Connection> {
        validated_db(
            self.source_db
                .as_deref()
                .context("受領元を再確認できません")?,
        )
    }
    fn authorized_page(&self, media_id: &str) -> Result<bool> {
        let db = self.source()?;
        for n in self.notices.iter().filter(|n| {
            matches!(n.state.as_str(), "partial" | "ready")
                && n.pages.iter().any(|p| p.media_id == media_id)
        }) {
            if post_public(&db, &n.post_id, &n.source_url, &self.source_instance)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn visible(&self) -> Result<Self> {
        let db = self.source()?;
        let mut copy = self.clone();
        copy.notices.clear();
        for n in &self.notices {
            if post_public(&db, &n.post_id, &n.source_url, &self.source_instance)? {
                copy.notices.push(n.clone());
            }
        }
        Ok(copy)
    }
}
pub async fn fetch_media(
    snapshot: &CatalogSnapshot,
    media_id: &str,
    variant: &str,
) -> Result<(String, Vec<u8>)> {
    ensure!(
        snapshot.authorized_page(media_id)?,
        "受領元の公開許可を確認できません"
    );
    ensure!(uuid(media_id), "無効なメディアID");
    let path = match variant {
        "thumbnail" => format!("/api/media/{media_id}/thumbnail?size=256"),
        "content" => format!("/api/media/{media_id}/content"),
        _ => anyhow::bail!("無効な画像種別"),
    };
    let result=tokio::time::timeout(Duration::from_secs(20),async{
        let mut stream=tokio::net::TcpStream::connect(("127.0.0.1",18865)).await?;
        stream.write_all(format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1:18865\r\nConnection: close\r\nAccept: image/jpeg,image/png,image/webp,image/gif\r\n\r\n").as_bytes()).await?;
        let mut bytes=Vec::new();
        stream.take((MAX_MEDIA+16384+1) as u64).read_to_end(&mut bytes).await?;
        let split=bytes.windows(4).position(|w| w==b"\r\n\r\n").context("画像応答の形式不明")?;
        ensure!(split<16384 && bytes.len()-split-4<=MAX_MEDIA,"画像サイズ上限");
        let head=std::str::from_utf8(&bytes[..split])?;
        let mut lines=head.lines();
        let first=lines.next().context("画像応答なし")?;
        ensure!(first.split_whitespace().nth(1)==Some("200"),"画像を取得できません");
        let mut mime=None;let mut length=None;
        for line in lines{
            if let Some((key,value))=line.split_once(':'){
                let value=value.trim();
                if key.eq_ignore_ascii_case("content-type"){ensure!(mime.is_none(),"応答重複");mime=Some(value.to_owned());}
                if key.eq_ignore_ascii_case("content-length"){ensure!(length.is_none(),"応答重複");length=Some(value.parse::<usize>()?);}
                ensure!(!key.eq_ignore_ascii_case("transfer-encoding")&&!key.eq_ignore_ascii_case("content-encoding"),"非対応の画像応答");
            }
        }
        let mime=mime.context("画像種別がありません")?;
        ensure!(matches!(mime.as_str(),"image/jpeg"|"image/png"|"image/webp"|"image/gif"),"画像種別不一致");
        let body=bytes.split_off(split+4);
        ensure!(!body.is_empty()&&length.is_none_or(|n| n==body.len()),"画像応答サイズ不一致");
        Ok::<_,anyhow::Error>((mime,body))
    }).await.context("画像取得が時間切れ")??;
    ensure!(
        snapshot.authorized_page(media_id)?,
        "受領元の公開許可が変更されました"
    );
    Ok(result)
}
pub struct CatalogSession {
    ip: Ipv4Addr,
    snapshot: CatalogSnapshot,
    token: String,
    expires: Instant,
    cancelled: AtomicBool,
    allowed: BTreeSet<String>,
    semaphore: tokio::sync::Semaphore,
}
#[derive(Deserialize)]
struct Auth {
    mode: String,
    target_uid: String,
    token: String,
}
impl CatalogSession {
    pub fn new(ip: Ipv4Addr, snapshot: CatalogSnapshot) -> Result<Arc<Self>> {
        ensure!(
            (ip.is_private() || ip.is_loopback()) && crate::archive::valid_uid(&snapshot.event_uid)
        );
        ensure!(snapshot.schema_version == 1 && snapshot.notices.len() <= MAX_NOTICES);
        ensure!(
            serde_json::to_vec(&snapshot)?.len() <= 2 * 1024 * 1024,
            "参照一覧のサイズ上限"
        );
        let allowed = snapshot
            .notices
            .iter()
            .filter(|n| matches!(n.state.as_str(), "partial" | "ready"))
            .flat_map(|n| n.pages.iter())
            .filter(|p| uuid(&p.media_id))
            .map(|p| p.media_id.clone())
            .collect();
        Ok(Arc::new(Self {
            ip,
            snapshot,
            token: format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            ),
            expires: Instant::now() + TTL,
            cancelled: AtomicBool::new(false),
            allowed,
            semaphore: tokio::sync::Semaphore::new(2),
        }))
    }
    pub fn qr(&self) -> String {
        format!(
            "http://{}:{}/catalog_refs?mode={MODE}&target_uid={}&token={}",
            self.ip, CATALOG_PORT, self.snapshot.event_uid, self.token
        )
    }
    pub fn bind(&self) -> std::io::Result<TcpListener> {
        let l = TcpListener::bind((self.ip, CATALOG_PORT))?;
        l.set_nonblocking(true)?;
        Ok(l)
    }
    pub fn remaining(&self) -> Duration {
        self.expires.saturating_duration_since(Instant::now())
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    fn auth(&self, peer: SocketAddr, a: &Auth) -> bool {
        let SocketAddr::V4(peer) = peer else {
            return false;
        };
        let local = (self.ip.is_loopback() && peer.ip().is_loopback())
            || (self.ip.is_private()
                && peer.ip().is_private()
                && self.ip.octets()[..3] == peer.ip().octets()[..3]);
        local
            && !self.cancelled.load(Ordering::Acquire)
            && Instant::now() < self.expires
            && a.mode == MODE
            && a.target_uid == self.snapshot.event_uid
            && a.token.len() == self.token.len()
            && a.token
                .bytes()
                .zip(self.token.bytes())
                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                == 0
    }
    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/catalog_refs", get(refs))
            .route("/catalog_media/{media_id}/{variant}", get(media))
            .with_state(self.clone())
    }
}
async fn refs(
    State(s): State<Arc<CatalogSession>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(a): Query<Auth>,
) -> Result<
    (
        [(header::HeaderName, &'static str); 1],
        Json<CatalogSnapshot>,
    ),
    StatusCode,
> {
    if !s.auth(peer, &a) {
        return Err(StatusCode::FORBIDDEN);
    }
    let snapshot = s
        .snapshot
        .visible()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(snapshot)))
}
async fn media(
    State(s): State<Arc<CatalogSession>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(a): Query<Auth>,
    RoutePath((id, variant)): RoutePath<(String, String)>,
) -> Response<Body> {
    if !s.auth(peer, &a)
        || !s.allowed.contains(&id)
        || !matches!(variant.as_str(), "thumbnail" | "content")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(_permit) = s.semaphore.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    match fetch_media(&s.snapshot, &id, &variant).await {
        Ok((mime, data)) if s.auth(peer, &a) => (
            [
                (header::CONTENT_TYPE, mime),
                (header::CACHE_CONTROL, "no-store".to_owned()),
            ],
            data,
        )
            .into_response(),
        _ => StatusCode::BAD_GATEWAY.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const MEDIA0: &str = "586f8cb9-0075-4570-a85e-25af6d59cb1b";
    const MEDIA1: &str = "119c671a-4c71-4e5b-abb2-4be89e0b2868";
    fn fixture() -> Result<(Connection, Connection, Connection)> {
        let s = Connection::open_in_memory()?;
        let o = Connection::open_in_memory()?;
        let a = Connection::open_in_memory()?;
        s.execute_batch("CREATE TABLE event_tweets(id TEXT PRIMARY KEY,username TEXT,tweet_url TEXT,tweet_date TEXT,event_type TEXT,event_date TEXT,space_number TEXT,circle_name TEXT,media_urls TEXT,notification_status TEXT);CREATE INDEX ix_user ON event_tweets(username);CREATE TABLE roster_accounts(id TEXT PRIMARY KEY,platform TEXT,handle TEXT,visibility TEXT,verified_at TEXT);CREATE TABLE roster_bindings(account_id TEXT,active INTEGER);CREATE TABLE roster_meta(singleton INTEGER PRIMARY KEY,instance_id TEXT);INSERT INTO roster_meta VALUES(1,'instance1');INSERT INTO roster_accounts VALUES('acct','twitter','example','public','verified');INSERT INTO roster_bindings VALUES('acct',1);INSERT INTO event_tweets VALUES('12345','example','https://x.com/example/status/12345','2026-12-31','結月プラザ3','2027-01-24','A01','Sample','[1,2]','sent');")?;
        o.execute_batch("CREATE TABLE mediaatlas_work_requests(id TEXT PRIMARY KEY,header TEXT);CREATE INDEX atlas_request_work ON mediaatlas_work_requests(CASE WHEN json_valid(header) THEN json_extract(header,'$.work_id') END);CREATE TABLE mediaatlas_outbox(id TEXT PRIMARY KEY,body TEXT,status TEXT,receipt TEXT);")?;
        a.execute_batch("CREATE TABLE producer48_requests(id TEXT PRIMARY KEY,header TEXT);CREATE TABLE producer48_request_slots(request_id TEXT,slot INTEGER,delivery_id TEXT,signature TEXT,PRIMARY KEY(request_id,slot));CREATE TABLE producer48_receipts(id TEXT PRIMARY KEY,signature TEXT,result TEXT);")?;
        let header = json!({"request_id":"stage:fixture","work_id":"12345","post_id":"12345","platform":"twitter","expected_pages":2,"is_log_only":false,"managed_store_id":"store1"});
        o.execute(
            "INSERT INTO mediaatlas_work_requests VALUES(?1,?2)",
            params!["stage:fixture", header.to_string()],
        )?;
        a.execute(
            "INSERT INTO producer48_requests VALUES(?1,?2)",
            params!["stage:fixture", header.to_string()],
        )?;
        Ok((s, o, a))
    }
    fn doc(uid: &str, name: &str) -> Result<EventDocument> {
        Ok(EventDocument::parse(&serde_json::to_vec(
            &json!({"event_uid":uid,"event":{"name":name,"date":"2027-01-24","venue":"Port Messe Nagoya A1–2","url":"https://example.org/event"},"circles":[{"id":"c1","name":"Sample","space":"A01","twitter_url":"https://x.com/example","checked":2,"items":[{"name":"book","checked":1}],"event_monitor_provenance":{"event_uid":"yukari-3","event_name":"結月プラザ3","event_date":"2027-01-24","post_id":"12345","source_url":"https://x.com/example/status/12345","circle_name":"Sample","space":"A01","circle_id":sha256_hex("Sample\0A01".as_bytes()),"instance_id":"instance1"}}]}),
        )?)?)
    }
    fn add_page(o: &Connection, a: &Connection, slot: u32, media: &str) -> Result<()> {
        let did = format!("delivery-{slot}");
        let sig = format!("signature-{slot}");
        let h = "a".repeat(64);
        let notice = json!({"slot":slot,"platform":"twitter","work_id":"12345","is_log_only":false,"notification_id":format!("n-{slot}"),"original_sha256":h,"derived_sha256":h,"original_size":100,"derived_size":100});
        let body = json!({"contract_version":2,"delivery_id":did,"manifest":{"request_id":"stage:fixture","work_id":"12345","post_id":"12345","platform":"twitter","expected_pages":2,"is_log_only":false},"notice":notice});
        let receipt = json!({"contract_version":2,"request_id":"stage:fixture","delivery_id":did,"position":slot,"managed_store_id":"store1","managed_bytes_verified":true,"legacy_acknowledged":false,"media_id":media,"notification_id":notice["notification_id"],"original_sha256":h,"derived_sha256":h,"original_size":100,"derived_size":100,"stage":"managed_preview_verified","original_custody":"managed_verified"});
        o.execute(
            "INSERT INTO mediaatlas_outbox VALUES(?1,?2,'verified',?3)",
            params![did, body.to_string(), receipt.to_string()],
        )?;
        a.execute(
            "INSERT INTO producer48_request_slots VALUES('stage:fixture',?1,?2,?3)",
            params![slot, did, sig],
        )?;
        a.execute(
            "INSERT INTO producer48_receipts VALUES(?1,?2,?3)",
            params![did, sig, receipt.to_string()],
        )?;
        Ok(())
    }
    #[test]
    fn partial_ready_event_identity_idempotent_preserves_purchase() -> Result<()> {
        let (s, o, a) = fixture()?;
        let e = doc("yukari-3", "結月プラザ3")?;
        let other = doc("akari-3", "紲星マルシェ3")?;
        let before = e.to_value();
        let x = collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(x.notices.len(), 1);
        assert_eq!(x.notices[0].state, "pending");
        assert!(x.notices[0].pages.is_empty());
        add_page(&o, &a, 0, MEDIA0)?;
        let x = collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(x.notices[0].state, "partial");
        assert_eq!(x.notices[0].verified_pages, 1);
        add_page(&o, &a, 1, MEDIA1)?;
        let x = collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(x.notices[0].state, "ready");
        assert_eq!(x.notices[0].verified_pages, 2);
        assert_eq!(x.notices[0].pages[1].media_id, MEDIA1);
        assert_eq!(
            collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?.notices,
            x.notices
        );
        // 同日・同会場の別イベントでは、48 が別イベントを指す投稿を画像付きで出さない。
        // 自動では紐付けず、人が確認できる未紐付け候補として理由付きで残す。
        let cross = collect_from(&other, "akari-3", &s, &o, &a, &CatalogLinks::default())?;
        assert!(cross.notices.iter().all(|n| n.state == "unlinked"));
        assert!(cross.notices.iter().all(|n| n.pages.is_empty()));
        assert!(
            cross
                .notices
                .iter()
                .all(|n| n.hint.contains("別のイベント"))
        );
        assert!(cross.notices.iter().all(|n| n.verified_pages == 0));
        assert_eq!(e.to_value(), before);
        Ok(())
    }
    #[test]
    fn wrong_signature_or_receipt_is_not_ready() -> Result<()> {
        let (s, o, a) = fixture()?;
        let e = doc("yukari-3", "結月プラザ3")?;
        add_page(&o, &a, 0, MEDIA0)?;
        add_page(&o, &a, 1, MEDIA1)?;
        a.execute(
            "UPDATE producer48_receipts SET signature='bad' WHERE id='delivery-1'",
            [],
        )?;
        let x = collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(x.notices[0].state, "partial");
        o.execute("UPDATE mediaatlas_outbox SET receipt=json_set(receipt,'$.derived_size',101) WHERE id='delivery-0'",[])?;
        let x = collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(x.notices[0].state, "unavailable");
        assert!(x.notices[0].pages.is_empty());
        Ok(())
    }
    #[test]
    fn session_auth_scope_cancel() -> Result<()> {
        let (s, o, a) = fixture()?;
        let e = doc("yukari-3", "結月プラザ3")?;
        add_page(&o, &a, 0, MEDIA0)?;
        let x = collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?;
        let session = CatalogSession::new(Ipv4Addr::new(192, 168, 2, 1), x)?;
        let mut auth = Auth {
            mode: MODE.into(),
            target_uid: "yukari-3".into(),
            token: session.token.clone(),
        };
        let peer: SocketAddr = "192.168.2.2:50000".parse()?;
        assert!(session.auth(peer, &auth));
        assert!(session.allowed.contains(MEDIA0));
        assert!(!session.allowed.contains(MEDIA1));
        auth.target_uid = "akari-3".into();
        assert!(!session.auth(peer, &auth));
        auth.target_uid = "yukari-3".into();
        assert!(!session.auth("192.168.3.2:50000".parse()?, &auth));
        session.cancel();
        assert!(!session.auth(peer, &auth));
        Ok(())
    }
    #[test]
    fn roster_and_same_name_uid_fail_closed() -> Result<()> {
        let (s, o, a) = fixture()?;
        let e = doc("yukari-3", "結月プラザ3")?;
        let other = doc("other-venue-uid", "結月プラザ3")?;
        add_page(&o, &a, 0, MEDIA0)?;
        add_page(&o, &a, 1, MEDIA1)?;
        let x = collect_from(
            &other,
            "other-venue-uid",
            &s,
            &o,
            &a,
            &CatalogLinks::default(),
        )?;
        assert_eq!(x.notices.len(), 1);
        // 48 の記載が別のイベントUIDを指す投稿は、画像を出さず未紐付け候補として残す。
        assert_eq!(x.notices[0].state, "unlinked");
        assert!(x.notices[0].pages.is_empty());
        assert!(x.notices[0].hint.contains("別のイベント"));
        // Generic event kind or absent date does not weaken previously established exact provenance.
        s.execute(
            "UPDATE event_tweets SET event_type='イベント参加告知',event_date=NULL",
            [],
        )?;
        assert_eq!(
            collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?.notices[0].state,
            "ready"
        );
        assert!(post_public(
            &s,
            "12345",
            "https://x.com/example/status/12345",
            "instance1"
        )?);
        assert!(!post_public(
            &s,
            "12345",
            "https://x.com/example/status/12345",
            "wrong-instance"
        )?);
        for change in [
            "UPDATE roster_accounts SET visibility='private'",
            "UPDATE roster_accounts SET visibility='public',verified_at=NULL",
            "UPDATE roster_accounts SET verified_at='verified';UPDATE roster_bindings SET active=0",
        ] {
            s.execute_batch(change)?;
            assert!(
                collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?
                    .notices
                    .is_empty()
            );
            assert!(!post_public(
                &s,
                "12345",
                "https://x.com/example/status/12345",
                "instance1"
            )?);
        }
        Ok(())
    }
    #[test]
    fn expected_page_mismatch_and_log_only_header_are_held() -> Result<()> {
        let (s, o, a) = fixture()?;
        let e = doc("yukari-3", "結月プラザ3")?;
        add_page(&o, &a, 0, MEDIA0)?;
        o.execute(
            "UPDATE mediaatlas_work_requests SET header=json_set(header,'$.expected_pages',1)",
            [],
        )?;
        let x = collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(x.notices[0].state, "unavailable");
        assert_eq!(x.notices[0].expected_pages, 2);
        o.execute("UPDATE mediaatlas_work_requests SET header=json_set(header,'$.expected_pages',2,'$.is_log_only',json('true'))",[])?;
        let x = collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(x.notices[0].state, "pending");
        assert!(x.notices[0].pages.is_empty());
        Ok(())
    }
    #[test]
    fn unregistered_and_pending_are_distinguished() -> Result<()> {
        let (s, o, a) = fixture()?;
        let e = doc("yukari-3", "結月プラザ3")?;
        // 48 の投入記録はあるが 100 の受領がまだ無い。
        let x = collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(x.notices[0].state, "pending");
        assert_eq!(x.notices[0].receipt, "pending");
        assert_eq!(x.notices[0].expected_pages, 2);
        assert!(x.notices[0].pages.is_empty());
        // 48 の投入記録が無い過去の投稿は「未登録」として区別し、再投入しない。
        o.execute("DELETE FROM mediaatlas_work_requests", [])?;
        let x = collect_from(&e, "yukari-3", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(x.notices[0].state, "unregistered");
        assert_eq!(x.notices[0].receipt, "unregistered");
        assert_eq!(x.notices[0].expected_pages, 2);
        assert!(x.notices[0].pages.is_empty());
        assert_eq!(
            o.query_row("SELECT count(*) FROM mediaatlas_work_requests", [], |r| {
                r.get::<_, u32>(0)
            })?,
            0
        );
        Ok(())
    }
    #[test]
    fn unlinked_notice_reports_100_receipt_without_changing_state() -> Result<()> {
        let (s, o, a) = fixture()?;
        let e = doc("other-venue-uid", "別イベント")?;
        // 48 の投入記録はあるが受領証がまだ無い。未紐付けのまま「100の登録待ち」。
        let pending = collect_from(&e, "other-venue-uid", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(pending.notices[0].state, "unlinked");
        assert_eq!(pending.notices[0].receipt, "pending");
        assert!(pending.notices[0].hint.contains("100の登録待ち"));
        assert!(!pending.notices[0].hint.contains("100に未登録"));
        // 100 が受領済みでも、このイベントに紐付いていなければ閲覧用のページは配らない。
        add_page(&o, &a, 0, MEDIA0)?;
        add_page(&o, &a, 1, MEDIA1)?;
        let ready = collect_from(&e, "other-venue-uid", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(ready.notices[0].state, "unlinked");
        assert_eq!(ready.notices[0].receipt, "ready");
        assert_eq!(ready.notices[0].verified_pages, 0);
        assert!(ready.notices[0].pages.is_empty());
        // 48 の投入記録が無い過去の投稿は「100に未登録」として区別し、再投入もしない。
        o.execute("DELETE FROM mediaatlas_work_requests", [])?;
        let unregistered =
            collect_from(&e, "other-venue-uid", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(unregistered.notices[0].state, "unlinked");
        assert_eq!(unregistered.notices[0].receipt, "unregistered");
        assert!(unregistered.notices[0].hint.contains("100に未登録"));
        assert_eq!(
            o.query_row("SELECT count(*) FROM mediaatlas_work_requests", [], |r| {
                r.get::<_, u32>(0)
            })?,
            0
        );
        Ok(())
    }
    #[test]
    fn desktop_confirmed_link_serves_a_post_without_48_event_uid() -> Result<()> {
        use crate::catalog_links::CatalogLinkStore;
        let (s, o, a) = fixture()?;
        let e = doc("other-venue-uid", "別イベント")?;
        let before = collect_from(&e, "other-venue-uid", &s, &o, &a, &CatalogLinks::default())?;
        assert_eq!(before.notices.len(), 1);
        assert_eq!(before.notices[0].state, "unlinked");
        assert!(before.notices[0].pages.is_empty());
        let key = before.notices[0].circle_key.clone();
        assert!(!key.is_empty());
        add_page(&o, &a, 0, MEDIA0)?;
        let dir = tempfile::tempdir()?;
        let store = CatalogLinkStore::new(dir.path().join("catalog_links.json"));
        let link = store.confirm(
            &e,
            "other-venue-uid",
            "12345",
            "https://x.com/example/status/12345",
            &key,
            "instance1",
        )?;
        assert_eq!(link.circle_name, "Sample");
        assert_eq!(link.space, "A01");
        let links = store.load()?;
        let after = collect_from(&e, "other-venue-uid", &s, &o, &a, &links)?;
        assert_eq!(after.notices[0].state, "partial");
        assert!(after.notices[0].manual);
        assert_eq!(after.notices[0].circle_name, "Sample");
        assert_eq!(after.notices[0].pages[0].media_id, MEDIA0);
        // 48 の証跡で確定しているイベントの判定は変わらない。
        let own = doc("yukari-3", "結月プラザ3")?;
        let x = collect_from(&own, "yukari-3", &s, &o, &a, &links)?;
        assert_eq!(x.notices[0].state, "partial");
        assert!(!x.notices[0].manual);
        // 同じ投稿を別のイベントにも関連付けることはできない。
        let other = doc("yukari-9", "別イベント2")?;
        assert!(
            store
                .confirm(
                    &other,
                    "yukari-9",
                    "12345",
                    "https://x.com/example/status/12345",
                    &key,
                    "instance1"
                )
                .is_err()
        );
        // 解除すると元の未紐付けに戻る。48/100 の記録には触れない。
        assert!(store.remove("other-venue-uid", "12345")?);
        let links = store.load()?;
        assert!(links.links.is_empty());
        let after = collect_from(&e, "other-venue-uid", &s, &o, &a, &links)?;
        assert_eq!(after.notices[0].state, "unlinked");
        assert!(after.notices[0].pages.is_empty());
        Ok(())
    }
}
