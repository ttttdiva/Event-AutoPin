//! 単一イベントの ZIP 検証・展開。旧端末の共有設定はイベントとは別扱いにする。
use anyhow::{Context, Result, ensure};
use eap_core::EventDocument;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Cursor, Read},
    path::Path,
};
use tempfile::TempDir;

pub const MAX_UPLOAD: usize = 256 * 1024 * 1024;
const TOTAL: u64 = 768 * 1024 * 1024;
pub struct Stage {
    dir: TempDir,
    pub event: EventDocument,
}
impl Stage {
    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}
/// 単一イベント同期で受け付けるUIDの形式。
pub fn valid_uid(uid: &str) -> bool {
    (1..=256).contains(&uid.len())
        && uid
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
fn validate_path(name: &str) -> Result<()> {
    ensure!(eap_core::archive_path::safe_archive_path(name)? == name);
    for s in name.split('/') {
        let stem = s
            .split('.')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        ensure!(
            !s.ends_with([' ', '.'])
                && !s.contains([':', '*', '?', '"', '<', '>', '|'])
                && !s.chars().any(char::is_control)
        );
        ensure!(
            !matches!(
                stem.as_str(),
                "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"
            ) && !["com", "lpt"].iter().any(|p| stem
                .strip_prefix(p)
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit()))
        );
    }
    Ok(())
}
fn asset(name: &str, content: bool) -> bool {
    name.split_once('/').is_some_and(|(prefix, _)| {
        matches!(prefix, "maps" | "event_image" | "circles" | "items")
            || (content && prefix == "assets")
    })
}
pub fn stage(bytes: &[u8], uid: &str, scratch: &Path) -> Result<Stage> {
    extract(bytes, Some(uid), ArchivePurpose::Incoming, scratch)
}

pub(crate) fn stage_legacy(bytes: &[u8], scratch: &Path) -> Result<Stage> {
    extract(bytes, None, ArchivePurpose::Legacy, scratch)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArchivePurpose {
    Incoming,
    Legacy,
    Outgoing,
}

impl ArchivePurpose {
    fn shared_cut(self, name: &str) -> bool {
        self == Self::Legacy
            && name
                .strip_prefix("default_cuts/")
                .is_some_and(|name| !name.contains('/'))
    }
}

struct InspectedArchive<'a> {
    event: EventDocument,
    zip: zip::ZipArchive<Cursor<&'a [u8]>>,
    targets: HashMap<String, (usize, u64)>,
}

fn inspect<'a>(
    bytes: &'a [u8],
    uid: Option<&str>,
    purpose: ArchivePurpose,
) -> Result<InspectedArchive<'a>> {
    ensure!(bytes.len() <= MAX_UPLOAD);
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))?;
    ensure!((1..=10_000).contains(&zip.len()));
    let mut total = 0;
    let mut seen = HashSet::new();
    let mut files = HashMap::new();
    let mut manifest = Value::Null;
    let mut event = None;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i)?;
        let name = f.name().trim_end_matches('/').to_owned();
        validate_path(&name)?;
        ensure!(
            seen.insert(name.to_lowercase())
                && f.unix_mode().is_none_or(|m| m & 0o170000 != 0o120000)
        );
        if f.is_dir() {
            let name = format!("{name}/");
            ensure!(asset(&name, true) || purpose.shared_cut(&name));
            continue;
        }
        let size = f.size();
        ensure!(size <= 128 * 1024 * 1024);
        total += size;
        ensure!(total <= TOTAL);
        match name.as_str() {
            "event.json" | "asset_manifest.json" => {
                let is_event = name == "event.json";
                ensure!(
                    size <= if is_event {
                        20 * 1024 * 1024
                    } else {
                        2 * 1024 * 1024
                    }
                );
                let mut buf = Vec::new();
                f.by_ref().take(size + 1).read_to_end(&mut buf)?;
                ensure!(buf.len() as u64 == size);
                let value: Value = serde_json::from_slice(&buf)?;
                if is_event {
                    if let Some(uid) = uid {
                        ensure!(value["event_uid"] == uid);
                    }
                    if let Some(raw) = value.get("event_uid") {
                        ensure!(raw.as_str().is_some_and(valid_uid));
                    }
                    event = Some(EventDocument::from_value(value)?);
                } else {
                    ensure!(value.is_object());
                    manifest = value;
                }
            }
            "circle_master.json" if purpose == ArchivePurpose::Legacy => {}
            _ => {
                ensure!(asset(&name, true) || purpose.shared_cut(&name));
                files.insert(name, (i, size));
            }
        }
    }
    let event = event.context("event.json がありません")?;
    if let Some(assets) = manifest.get("assets") {
        for entry in assets.as_object().context("assets形式")?.values() {
            ensure!(entry.is_object());
            for field in ["path", "paths", "original_names"] {
                if let Some(paths) = entry.get(field) {
                    for path in paths
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or(std::slice::from_ref(paths))
                    {
                        let name = path.as_str().context("asset形式")?;
                        validate_path(name)?;
                        let logical_name =
                            purpose == ArchivePurpose::Outgoing && field == "original_names";
                        ensure!(logical_name || asset(name, true) || purpose.shared_cut(name));
                    }
                }
            }
        }
    }
    let mut targets = HashMap::new();
    if let Some(aliases) = manifest.get("aliases") {
        for (name, source) in aliases.as_object().context("aliases形式")? {
            validate_path(name)?;
            let shared_cut = purpose.shared_cut(name);
            ensure!(
                asset(name, false)
                    || shared_cut
                    || (purpose == ArchivePurpose::Outgoing
                        && !matches!(name.as_str(), "event.json" | "asset_manifest.json"))
            );
            let key = source.as_str().context("source形式")?;
            let entry = *files.get(key).context("参照画像がありません")?;
            if !shared_cut {
                ensure!(!purpose.shared_cut(key));
                targets.insert(name.clone(), entry);
            }
        }
    }
    for (name, item) in files {
        if asset(&name, false) {
            targets.entry(name).or_insert(item);
        }
    }
    ensure!(targets.len() <= 10_000);
    Ok(InspectedArchive {
        event,
        zip,
        targets,
    })
}

/// 送信ZIPの論理名は既存の event.json に合わせて接頭辞なしでもよい。
/// 論理名をファイルとして展開せず、アーカイブ内の実体を検証する。
pub(crate) fn validate_outgoing(bytes: &[u8], uid: &str) -> Result<()> {
    let InspectedArchive {
        mut zip, targets, ..
    } = inspect(bytes, Some(uid), ArchivePurpose::Outgoing)?;
    let distinct = targets.into_values().collect::<HashSet<_>>();
    for (index, size) in distinct {
        ensure!(io::copy(&mut zip.by_index(index)?.take(size + 1), &mut io::sink())? == size);
    }
    Ok(())
}

fn extract(
    bytes: &[u8],
    uid: Option<&str>,
    purpose: ArchivePurpose,
    scratch: &Path,
) -> Result<Stage> {
    let InspectedArchive {
        mut event,
        mut zip,
        targets,
    } = inspect(bytes, uid, purpose)?;
    // Androidのイベント画像参照はファイル名だけだが、同梱先は event_image/ 配下。
    // PCで保存後もその画像を表示・再エクスポートできる実在の相対パスにそろえる。
    for key in ["event_image_filename", "event_image"] {
        if let Some(name) = event.event().str(key).filter(|name| !name.is_empty()) {
            validate_path(name)?;
            if !name.contains('/') {
                let archive_name = format!("event_image/{name}");
                if targets.contains_key(&archive_name) {
                    event.event_mut().set(key, archive_name);
                }
            }
        }
    }
    let dir = tempfile::tempdir_in(scratch)?;
    fs::write(
        dir.path().join("event.json"),
        serde_json::to_vec_pretty(&event.to_value())?,
    )?;
    let mut expanded = 0;
    for (name, (i, size)) in targets {
        expanded += size;
        ensure!(expanded <= TOTAL);
        let out = dir.path().join(name);
        fs::create_dir_all(out.parent().context("親ディレクトリ")?)?;
        let mut file = File::create_new(out)?;
        ensure!(io::copy(&mut zip.by_index(i)?.take(size + 1), &mut file)? == size);
    }
    Ok(Stage { dir, event })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn make_zip(entries: &[(&str, &[u8])]) -> Result<Vec<u8>> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in entries {
            writer.start_file(*name, zip::write::FileOptions::default())?;
            writer.write_all(data)?;
        }
        Ok(writer.finish()?.into_inner())
    }

    const EVENT: &[u8] = br#"{"event_uid":"ev1","event":{"name":"Example","event_image":"cover.jpg","event_image_filename":"cover.jpg"},"circles":[]}"#;
    const ASSET: &str = "assets/md5/aa/asset.jpg";

    #[test]
    fn legacy_ignores_shared_settings_but_publishes_event_image_alias() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let manifest = br#"{"assets":{"aa":{"path":"assets/md5/aa/asset.jpg","original_names":["event_image/cover.jpg","default_cuts/shared.jpg"]}},"aliases":{"event_image/cover.jpg":"assets/md5/aa/asset.jpg","default_cuts/shared.jpg":"assets/md5/aa/asset.jpg"}}"#;
        let bytes = make_zip(&[
            ("event.json", EVENT),
            ("asset_manifest.json", manifest),
            ("circle_master.json", b"{}"),
            ("default_cuts/extra.jpg", b"default cut"),
            (ASSET, b"event cover"),
        ])?;
        let received = stage_legacy(&bytes, scratch.path())?;
        assert!(!received.path().join("circle_master.json").exists());
        assert!(!received.path().join("default_cuts").exists());
        assert_eq!(
            fs::read(received.path().join("event_image/cover.jpg"))?,
            b"event cover"
        );
        assert_eq!(
            received.event.event().str("event_image_filename"),
            Some("event_image/cover.jpg")
        );
        assert!(stage(&bytes, "ev1", scratch.path()).is_err());

        let bad = make_zip(&[
            ("event.json", EVENT),
            ("default_cuts/../outside.jpg", b"bad"),
        ])?;
        assert!(stage_legacy(&bad, scratch.path()).is_err());
        Ok(())
    }

    #[test]
    fn incoming_event_image_basename_points_to_the_staged_file() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let bytes = make_zip(&[("event.json", EVENT), ("event_image/cover.jpg", b"cover")])?;
        let received = stage(&bytes, "ev1", scratch.path())?;
        let event = EventDocument::parse(&fs::read(received.path().join("event.json"))?)?;
        for key in ["event_image_filename", "event_image"] {
            let actual = event.event().str(key).context("画像の参照がありません")?;
            assert_eq!(fs::read(received.path().join(actual))?, b"cover");
        }
        Ok(())
    }
}
