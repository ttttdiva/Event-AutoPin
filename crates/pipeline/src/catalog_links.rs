//! 手動で確認した 48 投稿 → イベント/サークル の対応。
//!
//! 48 の検出通知に正しいイベントUIDが付かない投稿を、40 の画面から人が確定した結果を
//! 保持する。40 の正規ユーザーデータ（データルート直下）で、48/100 の正本や
//! イベント ZIP・派生キャッシュ `.runtime/eap` とは分離する。
//! 48/100 のデータベースは読み取りのみで、原本・軽量版の複製も作らない。
use crate::catalog_refs::{account_from_url, circle_key, exact_source, post};
use anyhow::{Context, Result, ensure};
use eap_core::{EventDocument, identity::first_event_identifier};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

pub const LINKS_FILE: &str = "catalog_links.json";
const SCHEMA_VERSION: u32 = 1;
const MAX_LINKS: usize = 2_000;
const MAX_URL: usize = 1_024;
const MAX_NAME: usize = 512;
const MAX_SPACE: usize = 256;
const MAX_INSTANCE: usize = 128;
const MAX_STAMP: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogLink {
    pub event_uid: String,
    pub platform: String,
    pub post_id: String,
    pub source_url: String,
    pub circle_key: String,
    pub circle_name: String,
    pub space: String,
    pub roster_instance: String,
    pub confirmed_at: String,
    pub revision: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LinksFile {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    links: Vec<CatalogLink>,
}

/// 照合に使える対応と、読み飛ばした内容の理由。壊れた 1 件で全体を止めない。
#[derive(Debug, Clone, Default)]
pub struct CatalogLinks {
    pub links: Vec<CatalogLink>,
    pub problems: Vec<String>,
}

impl CatalogLinks {
    pub fn get(&self, event_uid: &str, post_id: &str) -> Option<&CatalogLink> {
        self.links
            .iter()
            .find(|l| l.event_uid == event_uid && l.post_id == post_id)
    }
}

fn bounded(value: &str, max: usize) -> bool {
    !value.is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control)
}
fn optional(value: &str, max: usize) -> bool {
    value.chars().count() <= max && !value.chars().any(char::is_control)
}
fn valid_link(link: &CatalogLink) -> std::result::Result<(), &'static str> {
    if !crate::archive::valid_uid(&link.event_uid) {
        return Err("イベントUIDが不正");
    }
    if link.platform != "twitter" {
        return Err("未対応のプラットフォーム");
    }
    if !post(&link.post_id) {
        return Err("投稿IDが不正");
    }
    if !bounded(&link.source_url, MAX_URL) {
        return Err("元投稿URLが不正");
    }
    if !bounded(&link.circle_key, MAX_NAME) || !bounded(&link.circle_name, MAX_NAME) {
        return Err("サークル情報が不正");
    }
    if !optional(&link.space, MAX_SPACE) {
        return Err("配置番号が不正");
    }
    if !bounded(&link.roster_instance, MAX_INSTANCE) {
        return Err("検出元が不正");
    }
    if !bounded(&link.confirmed_at, MAX_STAMP)
        || chrono::DateTime::parse_from_rfc3339(&link.confirmed_at).is_err()
    {
        return Err("確認時刻が不正");
    }
    if link.revision == 0 {
        return Err("版が不正");
    }
    Ok(())
}

/// 正規ユーザーデータ `catalog_links.json` の読み書き。書き込みは同一フォルダ内の
/// 一時ファイル + rename で、途中状態を残さない。
pub struct CatalogLinkStore {
    path: PathBuf,
}

impl CatalogLinkStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    fn read_file(&self) -> Result<LinksFile> {
        let raw = match fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(LinksFile {
                    schema_version: SCHEMA_VERSION,
                    links: Vec::new(),
                });
            }
            Err(e) => return Err(e).context("手動関連付けの保存内容を開けません"),
        };
        let file: LinksFile =
            serde_json::from_str(&raw).context("手動関連付けの保存内容を読み取れません")?;
        ensure!(
            file.schema_version == SCHEMA_VERSION,
            "手動関連付けの保存形式が未対応です"
        );
        ensure!(file.links.len() <= MAX_LINKS, "手動関連付けが多すぎます");
        Ok(file)
    }
    fn write_file(&self, file: &LinksFile) -> Result<()> {
        ensure!(file.links.len() <= MAX_LINKS, "手動関連付けが多すぎます");
        let dir = self
            .path
            .parent()
            .context("手動関連付けの保存先が不正です")?;
        fs::create_dir_all(dir)?;
        let mut links = file.links.clone();
        links.sort_by(|a, b| {
            a.event_uid
                .cmp(&b.event_uid)
                .then_with(|| a.post_id.cmp(&b.post_id))
        });
        let mut payload = serde_json::to_vec_pretty(&LinksFile {
            schema_version: SCHEMA_VERSION,
            links,
        })?;
        payload.push(b'\n');
        let tmp = self.path.with_extension("json.tmp");
        {
            let mut handle = File::create(&tmp)?;
            handle.write_all(&payload)?;
            handle.sync_all()?;
        }
        fs::rename(&tmp, &self.path).context("手動関連付けを保存できません")?;
        Ok(())
    }
    /// 照合に使える対応だけを返す。同一投稿が複数イベントにある場合は誤紐付けを
    /// 避けるためどちらも使わない。
    pub fn load(&self) -> Result<CatalogLinks> {
        let file = self.read_file()?;
        let mut problems = Vec::new();
        let mut best: BTreeMap<(String, String), CatalogLink> = BTreeMap::new();
        for link in file.links {
            if let Err(reason) = valid_link(&link) {
                problems.push(format!("{}: {reason}", link.post_id));
                continue;
            }
            let key = (link.event_uid.clone(), link.post_id.clone());
            match best.get(&key) {
                Some(prev) if prev.revision >= link.revision => {}
                _ => {
                    best.insert(key, link);
                }
            }
        }
        let mut per_post: BTreeMap<String, Vec<CatalogLink>> = BTreeMap::new();
        for (_, link) in best {
            per_post.entry(link.post_id.clone()).or_default().push(link);
        }
        let mut links = Vec::new();
        for (post_id, group) in per_post {
            let mut events: Vec<&str> = group.iter().map(|l| l.event_uid.as_str()).collect();
            events.sort_unstable();
            events.dedup();
            if events.len() > 1 {
                problems.push(format!(
                    "{post_id}: 複数のイベントに手動関連付けされています"
                ));
                continue;
            }
            links.extend(group);
        }
        Ok(CatalogLinks { links, problems })
    }
    /// 画面で選んだ 1 件を確定する。48 の証跡が無い投稿でも、既存イベントの
    /// サークル・元投稿URL・検出元が厳密に一致する時だけ記録する。
    pub fn confirm(
        &self,
        document: &EventDocument,
        event_uid: &str,
        post_id: &str,
        source_url: &str,
        wanted_circle_key: &str,
        roster_instance: &str,
    ) -> Result<CatalogLink> {
        ensure!(
            crate::archive::valid_uid(event_uid)
                && first_event_identifier(&document.to_value()).as_deref() == Some(event_uid),
            "イベントUIDが一致しません"
        );
        ensure!(post(post_id), "投稿IDが不正です");
        ensure!(bounded(source_url, MAX_URL), "元投稿URLが不正です");
        ensure!(bounded(wanted_circle_key, MAX_NAME), "サークルが不正です");
        ensure!(bounded(roster_instance, MAX_INSTANCE), "検出元が不正です");
        let mut matched: Vec<(String, String, String)> = Vec::new();
        for c in document.circles() {
            let Some(account) = account_from_url(c.text("twitter_url")) else {
                continue;
            };
            let key = circle_key(
                event_uid,
                &account,
                c.name(),
                c.hall(),
                c.space(),
                c.text("id"),
            );
            if key == wanted_circle_key {
                matched.push((account, c.name().to_owned(), c.space().to_owned()));
            }
        }
        ensure!(matched.len() == 1, "このサークルを一意に確認できません");
        let (account, circle_name, space) = matched.remove(0);
        ensure!(
            exact_source(source_url, &account, post_id),
            "元投稿URLがこのサークルの投稿ではありません"
        );
        let mut file = self.read_file()?;
        let entry = CatalogLink {
            event_uid: event_uid.to_owned(),
            platform: "twitter".into(),
            post_id: post_id.to_owned(),
            source_url: source_url.to_owned(),
            circle_key: wanted_circle_key.to_owned(),
            circle_name,
            space,
            roster_instance: roster_instance.to_owned(),
            confirmed_at: chrono::Utc::now().to_rfc3339(),
            revision: 1,
        };
        if let Some(other) = file
            .links
            .iter()
            .find(|l| l.post_id == post_id && l.event_uid != event_uid && valid_link(l).is_ok())
        {
            anyhow::bail!(
                "この投稿は別のイベント（{}）に関連付け済みです",
                other.event_uid
            );
        }
        let existing = file
            .links
            .iter()
            .find(|l| l.event_uid == event_uid && l.post_id == post_id)
            .cloned();
        if let Some(previous) = existing {
            if previous.circle_key == entry.circle_key
                && previous.source_url == entry.source_url
                && previous.roster_instance == entry.roster_instance
            {
                // 同じ確認のやり直しは記録を増やさない。
                return Ok(previous);
            }
            let mut updated = entry;
            updated.revision = previous.revision.saturating_add(1);
            updated.confirmed_at = previous.confirmed_at;
            file.links
                .retain(|l| !(l.event_uid == event_uid && l.post_id == post_id));
            file.links.push(updated.clone());
            self.write_file(&file)?;
            return Ok(updated);
        }
        file.links.push(entry.clone());
        self.write_file(&file)?;
        Ok(entry)
    }
    /// 手動の対応を外す。48/100 の記録には触れない。
    pub fn remove(&self, event_uid: &str, post_id: &str) -> Result<bool> {
        let mut file = self.read_file()?;
        let before = file.links.len();
        file.links
            .retain(|l| !(l.event_uid == event_uid && l.post_id == post_id));
        if file.links.len() == before {
            return Ok(false);
        }
        self.write_file(&file)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    fn entry(event_uid: &str, post_id: &str) -> CatalogLink {
        CatalogLink {
            event_uid: event_uid.into(),
            platform: "twitter".into(),
            post_id: post_id.into(),
            source_url: format!("https://x.com/example/status/{post_id}"),
            circle_key: "id:c1".into(),
            circle_name: "Sample".into(),
            space: "A01".into(),
            roster_instance: "instance1".into(),
            confirmed_at: "2026-12-31T00:00:00Z".into(),
            revision: 1,
        }
    }
    fn write(path: &Path, links: Vec<CatalogLink>) {
        let payload = serde_json::to_vec(
            &serde_json::json!({"schema_version": SCHEMA_VERSION, "links": links}),
        )
        .unwrap();
        fs::write(path, payload).unwrap();
    }
    #[test]
    fn valid_links_load_and_broken_ones_are_reported() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("catalog_links.json");
        let mut bad_platform = entry("event-a", "222");
        bad_platform.platform = "instagram".into();
        let mut bad_revision = entry("event-a", "333");
        bad_revision.revision = 0;
        let mut bad_stamp = entry("event-a", "444");
        bad_stamp.confirmed_at = "not a time".into();
        write(
            &path,
            vec![
                entry("event-a", "111"),
                bad_platform,
                bad_revision,
                bad_stamp,
            ],
        );
        let links = CatalogLinkStore::new(&path).load()?;
        assert_eq!(links.links.len(), 1);
        assert!(links.get("event-a", "111").is_some());
        assert!(links.get("event-a", "222").is_none());
        assert_eq!(links.problems.len(), 3);
        Ok(())
    }
    #[test]
    fn same_post_in_two_events_is_not_used() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("catalog_links.json");
        write(
            &path,
            vec![entry("event-a", "111"), entry("event-b", "111")],
        );
        let links = CatalogLinkStore::new(&path).load()?;
        assert!(links.links.is_empty());
        assert_eq!(links.problems.len(), 1);
        Ok(())
    }
    #[test]
    fn remove_reports_whether_a_link_existed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("catalog_links.json");
        let store = CatalogLinkStore::new(&path);
        assert!(store.load()?.links.is_empty());
        write(&path, vec![entry("event-a", "111")]);
        assert!(store.remove("event-a", "111")?);
        assert!(!store.remove("event-a", "111")?);
        assert!(store.load()?.links.is_empty());
        Ok(())
    }
    #[test]
    fn unsupported_or_oversized_files_are_rejected() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("catalog_links.json");
        fs::write(&path, br#"{"schema_version":2,"links":[]}"#)?;
        assert!(CatalogLinkStore::new(&path).load().is_err());
        fs::write(&path, b"not json")?;
        assert!(CatalogLinkStore::new(&path).load().is_err());
        write(
            &path,
            (0..=MAX_LINKS)
                .map(|i| entry("event-a", &format!("{}", 1000 + i)))
                .collect(),
        );
        assert!(CatalogLinkStore::new(&path).load().is_err());
        Ok(())
    }
}
