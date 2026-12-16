//! Rust 側のモバイル同期 ZIP 生成（単一イベント同期・一括同期）。
//! `desktop_bridge.py` と同じ `asset_manifest.json`・`sync_bundle.json` 契約を出力する。
use anyhow::{Context, Result, ensure};
use eap_core::{
    archive_path::safe_archive_path,
    identity::{asset_set_hash, event_content_hash, first_event_identifier, sha256_hex},
};
use eap_store::assets::event_asset_entries;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use zip::{ZipWriter, write::FileOptions};

const FULL_SYNC_FORMAT: &str = "eventtrail_full_sync";
const FULL_SYNC_LEGACY_FORMAT_VERSION: u64 = 1;
const FULL_SYNC_MANIFEST_VERSION: u64 = 2;

#[derive(Debug, Deserialize)]
pub struct MobileZipParams {
    pub event_json: PathBuf,
    pub output_dir: PathBuf,
    pub zip_output_path: PathBuf,
    #[serde(default = "default_true")]
    pub include_shared_settings: bool,
    #[serde(default)]
    pub project_root: Option<PathBuf>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize)]
pub struct MobileZipReport {
    pub status: &'static str,
    pub job: &'static str,
    pub timestamp: String,
    pub zip_path: String,
    pub event_images: usize,
    pub circle_images: usize,
    pub item_images: usize,
    pub map_images: usize,
    pub default_cuts: usize,
    pub total_size: u64,
}

#[derive(Debug, Deserialize)]
pub struct FullSyncZipParams {
    #[serde(default)]
    pub project_root: Option<PathBuf>,
    pub zip_output_path: PathBuf,
}

#[derive(Debug, Serialize)]
pub struct FullSyncZipReport {
    pub status: &'static str,
    pub job: &'static str,
    pub timestamp: String,
    pub zip_path: String,
    pub event_count: usize,
    pub file_count: usize,
    pub image_count: usize,
    pub default_cut_count: usize,
    pub total_size: u64,
}

fn check_not_symlink(path: &Path, label: &str) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    let linked = std::os::windows::fs::MetadataExt::file_attributes(&info) & 0x400 != 0;
    #[cfg(not(windows))]
    let linked = info.is_symlink();
    ensure!(
        !linked,
        "{label} がリンクを経由しています: {}",
        path.display()
    );
    Ok(())
}

fn resolve_contained_asset(root: &Path, reference: &str, label: &str) -> Result<(PathBuf, String)> {
    let trimmed = reference.trim();
    ensure!(!trimmed.is_empty(), "{label} の参照が空です");
    let logical = safe_archive_path(trimmed)?;
    let canonical_root = fs::canonicalize(root)?;
    let mut candidate = canonical_root.clone();
    for seg in logical.split('/') {
        candidate.push(seg);
        if candidate.exists() {
            check_not_symlink(&candidate, label)?;
        }
    }
    if candidate.exists() {
        let resolved = fs::canonicalize(&candidate)?;
        ensure!(
            resolved.starts_with(&canonical_root),
            "{label} がルート外を参照しています: {trimmed}"
        );
        return Ok((resolved, logical));
    }
    Ok((candidate, logical))
}

fn is_map_image_candidate(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("map_")
        && (lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".png")
            || lower.ends_with(".webp"))
}

fn is_image_ext(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp"
        )
    })
}

fn write_zip_atomically<F>(zip_path: &Path, build: F) -> Result<u64>
where
    F: FnOnce(&mut ZipWriter<File>) -> Result<()>,
{
    let parent = zip_path
        .parent()
        .context("ZIP 出力先の親ディレクトリがありません")?;
    fs::create_dir_all(parent)?;
    let tmp = tempfile::NamedTempFile::new_in(parent)?;
    let file = tmp.reopen()?;
    let mut writer = ZipWriter::new(file);
    build(&mut writer)?;
    let file = writer.finish()?;
    file.sync_all()?;
    drop(file);
    tmp.persist(zip_path)?;
    Ok(fs::metadata(zip_path)?.len())
}

#[allow(clippy::too_many_arguments)]
fn add_content_addressed_asset(
    writer: &mut ZipWriter<File>,
    source_path: &Path,
    archive_name: &str,
    source_root: &Path,
    single_event_sync: bool,
    added_assets: &mut HashSet<String>,
    assets_map: &mut Map<String, Value>,
    aliases_map: &mut Map<String, Value>,
) -> Result<bool> {
    let canonical_root = fs::canonicalize(source_root)?;
    if !source_path.exists() || !source_path.is_file() {
        return Ok(false);
    }
    let resolved = fs::canonicalize(source_path)?;
    ensure!(
        resolved.starts_with(&canonical_root),
        "アセットがルート外を参照しています: {}",
        source_path.display()
    );
    let logical_name = safe_archive_path(archive_name)?;
    if single_event_sync
        && logical_name
            .to_ascii_lowercase()
            .starts_with("default_cuts/")
    {
        return Ok(false);
    }
    let mut bytes = Vec::new();
    File::open(&resolved)?.read_to_end(&mut bytes)?;
    let content_hash = sha256_hex(&bytes);
    let ext = resolved
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .or_else(|| {
            Path::new(&logical_name)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.to_ascii_lowercase()))
        })
        .unwrap_or_else(|| ".bin".to_owned());
    let asset_name = format!(
        "assets/sha256/{}/{}{}",
        &content_hash[..2],
        content_hash,
        ext
    );
    if added_assets.insert(asset_name.clone()) {
        writer.start_file(&asset_name, FileOptions::default())?;
        writer.write_all(&bytes)?;
    }
    let entry = assets_map.entry(content_hash.clone()).or_insert_with(|| {
        json!({
            "algorithm": "sha256",
            "hash": content_hash,
            "path": asset_name,
            "size": bytes.len(),
            "original_names": [],
        })
    });
    if let Some(names) = entry
        .get_mut("original_names")
        .and_then(Value::as_array_mut)
    {
        let val = Value::String(logical_name.clone());
        if !names.contains(&val) {
            names.push(val);
        }
    }
    aliases_map.insert(logical_name, Value::String(asset_name));
    Ok(true)
}

pub fn create_mobile_zip(params: &MobileZipParams) -> Result<MobileZipReport> {
    ensure!(
        params.event_json.exists(),
        "event.json が見つかりません: {}",
        params.event_json.display()
    );
    ensure!(
        params.output_dir.exists(),
        "出力ディレクトリが見つかりません: {}",
        params.output_dir.display()
    );
    let single_event_sync = !params.include_shared_settings;
    let raw_event = fs::read_to_string(&params.event_json)?;
    let data: Value = serde_json::from_str(raw_event.trim_start_matches('\u{feff}'))?;
    ensure!(
        data.is_object(),
        "event.json のルートはオブジェクトである必要があります"
    );

    let mut event_image_files = Vec::new();
    if let Some(event_info) = data.get("event").and_then(Value::as_object) {
        for key in ["event_image_filename", "event_image"] {
            if let Some(s) = event_info.get(key).and_then(Value::as_str) {
                let t = s.trim();
                if !t.is_empty() {
                    event_image_files.push(t.to_owned());
                }
            }
        }
    }

    let mut circle_image_files = Vec::new();
    let mut item_image_files = Vec::new();
    if let Some(circles) = data.get("circles").and_then(Value::as_array) {
        for circle in circles {
            if let Some(cut) = circle.get("circle_cut_filename").and_then(Value::as_str)
                && !cut.is_empty()
            {
                circle_image_files.push(cut.to_owned());
            }
            if let Some(items) = circle.get("item_images").and_then(Value::as_array) {
                for img in items {
                    if let Some(p) = img.get("path").and_then(Value::as_str)
                        && !p.is_empty()
                    {
                        item_image_files.push(p.to_owned());
                    }
                }
            }
        }
    }

    let mut map_image_files = Vec::new();
    if let Some(maps) = data
        .get("event")
        .and_then(|e| e.get("maps"))
        .and_then(Value::as_array)
    {
        for m in maps {
            if let Some(f) = m.get("filename").and_then(Value::as_str) {
                let t = f.trim();
                if !t.is_empty() {
                    map_image_files.push(t.to_owned());
                }
            }
        }
    }
    for entry in fs::read_dir(&params.output_dir)? {
        let entry = entry?;
        if entry.path().is_file()
            && let Some(name) = entry.file_name().to_str()
            && is_map_image_candidate(name)
        {
            map_image_files.push(name.to_owned());
        }
    }

    let mut prepared_event = Vec::new();
    for fname in event_image_files {
        let (src, logical_ref) =
            resolve_contained_asset(&params.output_dir, &fname, "event image")?;
        let base = logical_ref.rsplit('/').next().unwrap_or(&logical_ref);
        let archive_name = safe_archive_path(&format!("event_image/{base}"))?;
        prepared_event.push((src, archive_name, params.output_dir.clone()));
    }
    // サークルカット・頒布物画像・マップの論理名は event.json の参照そのものにする。
    // モバイル側は event.json の参照で `asset_manifest.aliases` を引くため（旧 Python 版と同じ契約）、
    // ここで接頭辞やディレクトリを付け替えると参照が解決できなくなる。
    let mut prepared_circle = Vec::new();
    for fname in circle_image_files {
        let (src, logical_ref) = resolve_contained_asset(&params.output_dir, &fname, "circle")?;
        prepared_circle.push((src, logical_ref, params.output_dir.clone()));
    }
    let mut prepared_item = Vec::new();
    for fname in item_image_files {
        let (src, logical_ref) = resolve_contained_asset(&params.output_dir, &fname, "item")?;
        prepared_item.push((src, logical_ref, params.output_dir.clone()));
    }
    let mut prepared_map = Vec::new();
    for fname in map_image_files {
        let (src, logical_ref) = resolve_contained_asset(&params.output_dir, &fname, "map")?;
        prepared_map.push((src, logical_ref, params.output_dir.clone()));
    }

    let root_dir = params.project_root.clone().or_else(|| {
        params
            .output_dir
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    });
    let mut prepared_default = Vec::new();
    let mut circle_master_path = None;
    if !single_event_sync && let Some(ref root) = root_dir {
        let cm = root.join("circle_master.json");
        if cm.is_file() {
            circle_master_path = Some(cm);
        }
        let cuts_dir = root.join("default_cuts");
        if cuts_dir.is_dir() {
            for entry in fs::read_dir(&cuts_dir)? {
                let entry = entry?;
                let p = entry.path();
                if p.is_file()
                    && let Some(name) = p.file_name().and_then(|n| n.to_str())
                {
                    let (src, _) = resolve_contained_asset(&cuts_dir, name, "default cut")?;
                    let archive_name = safe_archive_path(&format!("default_cuts/{name}"))?;
                    prepared_default.push((src, archive_name, cuts_dir.clone()));
                }
            }
        }
    }

    let mut event_image_count = 0usize;
    let mut circle_count = 0usize;
    let mut item_count = 0usize;
    let mut map_count = 0usize;
    let mut default_cut_count = 0usize;

    let total_size = write_zip_atomically(&params.zip_output_path, |writer| {
        writer.start_file("event.json", FileOptions::default())?;
        writer.write_all(&serde_json::to_vec_pretty(&data)?)?;

        if let Some(cm_path) = &circle_master_path {
            writer.start_file("circle_master.json", FileOptions::default())?;
            writer.write_all(&fs::read(cm_path)?)?;
        }

        let mut added_assets = HashSet::new();
        let mut assets_map = Map::new();
        let mut aliases_map = Map::new();

        for (src, name, root) in &prepared_default {
            if add_content_addressed_asset(
                writer,
                src,
                name,
                root,
                single_event_sync,
                &mut added_assets,
                &mut assets_map,
                &mut aliases_map,
            )? {
                default_cut_count += 1;
            }
        }
        for (src, name, root) in &prepared_event {
            if add_content_addressed_asset(
                writer,
                src,
                name,
                root,
                single_event_sync,
                &mut added_assets,
                &mut assets_map,
                &mut aliases_map,
            )? {
                event_image_count += 1;
            }
        }
        for (src, name, root) in &prepared_circle {
            if add_content_addressed_asset(
                writer,
                src,
                name,
                root,
                single_event_sync,
                &mut added_assets,
                &mut assets_map,
                &mut aliases_map,
            )? {
                circle_count += 1;
            }
        }
        for (src, name, root) in &prepared_item {
            if add_content_addressed_asset(
                writer,
                src,
                name,
                root,
                single_event_sync,
                &mut added_assets,
                &mut assets_map,
                &mut aliases_map,
            )? {
                item_count += 1;
            }
        }
        for (src, name, root) in &prepared_map {
            if add_content_addressed_asset(
                writer,
                src,
                name,
                root,
                single_event_sync,
                &mut added_assets,
                &mut assets_map,
                &mut aliases_map,
            )? {
                map_count += 1;
            }
        }

        let manifest = json!({
            "format": "eventtrail_asset_manifest",
            "format_version": 1,
            "assets": Value::Object(assets_map),
            "aliases": Value::Object(aliases_map),
        });
        writer.start_file("asset_manifest.json", FileOptions::default())?;
        writer.write_all(&serde_json::to_vec_pretty(&manifest)?)?;
        Ok(())
    })?;

    Ok(MobileZipReport {
        status: "ok",
        job: "create_mobile_zip",
        timestamp: chrono::Utc::now().to_rfc3339(),
        zip_path: params.zip_output_path.display().to_string(),
        event_images: event_image_count,
        circle_images: circle_count,
        item_images: item_count,
        map_images: map_count,
        default_cuts: default_cut_count,
        total_size,
    })
}

fn collect_default_cuts(cuts_dir: &Path, out: &mut Vec<(PathBuf, String)>) -> Result<()> {
    let canonical_root = fs::canonicalize(cuts_dir)?;
    let mut stack = vec![canonical_root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            check_not_symlink(&path, "default_cuts")?;
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                let resolved = fs::canonicalize(&path)?;
                ensure!(
                    resolved.starts_with(&canonical_root),
                    "default_cuts 外のファイルです: {}",
                    path.display()
                );
                let rel = resolved.strip_prefix(&canonical_root)?;
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                out.push((
                    resolved,
                    safe_archive_path(&format!("default_cuts/{rel_str}"))?,
                ));
            }
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(())
}

pub fn create_mobile_full_sync_zip(params: &FullSyncZipParams) -> Result<FullSyncZipReport> {
    let project_root = match &params.project_root {
        Some(p) => fs::canonicalize(p)?,
        None => std::env::current_dir()?,
    };
    let events_dir = project_root.join("events");
    ensure!(
        events_dir.is_dir(),
        "events ディレクトリが見つかりません: {}",
        events_dir.display()
    );

    let mut event_dirs: Vec<PathBuf> = fs::read_dir(&events_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir() && p.join("event.json").is_file())
        .collect();
    event_dirs.sort_by(|a, b| a.file_name().cmp(&b.file_name()));

    let mut prepared_events = Vec::with_capacity(event_dirs.len());
    for dir in &event_dirs {
        let json_path = dir.join("event.json");
        let raw = fs::read_to_string(&json_path)?;
        let data: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
        ensure!(
            data.is_object(),
            "event.json のルートはオブジェクトである必要があります"
        );
        let uid = first_event_identifier(&data).context("event UID がありません")?;
        prepared_events.push((dir.clone(), uid, data, raw));
    }

    let mut event_count = 0usize;
    let mut file_count = 0usize;
    let mut image_count = 0usize;
    let mut default_cut_count = 0usize;

    let total_size = write_zip_atomically(&params.zip_output_path, |writer| {
        let mut bundle_events = Vec::new();
        let mut shared_assets: BTreeMap<String, Value> = BTreeMap::new();
        let mut aliases_map = Map::new();
        let mut events_manifest = Map::new();

        for (dir, uid, data, raw) in &prepared_events {
            let slug = dir
                .file_name()
                .and_then(|n| n.to_str())
                .context("イベントディレクトリ名が不正です")?;
            let archive_prefix = safe_archive_path(&format!("events/{slug}"))?;
            writer.start_file(
                format!("{archive_prefix}/event.json"),
                FileOptions::default(),
            )?;
            writer.write_all(raw.as_bytes())?;
            file_count += 1;

            let entries = event_asset_entries(dir, &[params.zip_output_path.as_path()])?;
            let mut event_asset_manifest = Vec::with_capacity(entries.len());
            for asset in &entries {
                let src = dir.join(&asset.path);
                let logical_path = safe_archive_path(&format!("{archive_prefix}/{}", asset.path))?;
                writer.start_file(&logical_path, FileOptions::default())?;
                writer.write_all(&fs::read(&src)?)?;
                file_count += 1;
                if is_image_ext(&src) {
                    image_count += 1;
                }

                event_asset_manifest.push(json!({
                    "path": logical_path,
                    "algorithm": asset.algorithm,
                    "hash": asset.hash,
                    "size": asset.size,
                }));

                let shared = shared_assets.entry(asset.hash.clone()).or_insert_with(|| {
                    json!({
                        "algorithm": asset.algorithm,
                        "hash": asset.hash,
                        "size": asset.size,
                        "paths": [],
                    })
                });
                if let Some(paths) = shared.get_mut("paths").and_then(Value::as_array_mut) {
                    let val = Value::String(logical_path.clone());
                    if !paths.contains(&val) {
                        paths.push(val);
                    }
                }
                aliases_map.insert(logical_path.clone(), Value::String(logical_path));
            }

            let content_hash = event_content_hash(data, Some(&entries));
            let asset_hash = asset_set_hash(&entries);
            events_manifest.insert(
                uid.clone(),
                json!({
                    "event_uid": uid,
                    "asset_set_hash": asset_hash,
                    "assets": event_asset_manifest,
                }),
            );

            let meta = data.get("event").and_then(Value::as_object);
            let name = meta
                .and_then(|m| m.get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(slug);
            let date = meta
                .and_then(|m| m.get("date"))
                .cloned()
                .unwrap_or(Value::Null);

            bundle_events.push(json!({
                "slug": slug,
                "path": format!("{archive_prefix}/event.json"),
                "name": name,
                "date": date,
                "file_count": entries.len() + 1,
                "image_count": entries.iter().filter(|a| is_image_ext(Path::new(&a.path))).count(),
                "event_uid": uid,
                "content_hash": content_hash,
                "asset_set_hash": asset_hash,
                "asset_manifest_path": "asset_manifest.json",
            }));
            event_count += 1;
        }

        let cm_path = project_root.join("circle_master.json");
        let has_cm = cm_path.is_file();
        if has_cm {
            writer.start_file("circle_master.json", FileOptions::default())?;
            writer.write_all(&fs::read(&cm_path)?)?;
            file_count += 1;
        }

        let cuts_dir = project_root.join("default_cuts");
        if cuts_dir.is_dir() {
            let mut cuts = Vec::new();
            collect_default_cuts(&cuts_dir, &mut cuts)?;
            for (src, archive_name) in cuts {
                writer.start_file(&archive_name, FileOptions::default())?;
                writer.write_all(&fs::read(&src)?)?;
                file_count += 1;
                default_cut_count += 1;
            }
        }

        let sync_bundle = json!({
            "format": FULL_SYNC_FORMAT,
            "format_version": FULL_SYNC_LEGACY_FORMAT_VERSION,
            "manifest_version": FULL_SYNC_MANIFEST_VERSION,
            "sync_mode": "full",
            "capabilities": [
                "stable_event_uid",
                "event_content_hash",
                "asset_set_hash",
                "asset_manifest",
            ],
            "generated_at": chrono::Utc::now().to_rfc3339(),
            "event_count": event_count,
            "events": bundle_events,
            "includes": {
                "circle_master": has_cm,
                "default_cuts": default_cut_count,
            },
            "asset_manifest_path": "asset_manifest.json",
        });
        writer.start_file("sync_bundle.json", FileOptions::default())?;
        writer.write_all(&serde_json::to_vec_pretty(&sync_bundle)?)?;

        let assets_obj: Map<String, Value> = shared_assets.into_iter().collect();
        let asset_manifest = json!({
            "format": "eventtrail_asset_manifest",
            "format_version": 1,
            "manifest_version": FULL_SYNC_MANIFEST_VERSION,
            "algorithm": "sha256",
            "assets": Value::Object(assets_obj),
            "aliases": Value::Object(aliases_map),
            "events": Value::Object(events_manifest),
        });
        writer.start_file("asset_manifest.json", FileOptions::default())?;
        writer.write_all(&serde_json::to_vec_pretty(&asset_manifest)?)?;
        Ok(())
    })?;

    Ok(FullSyncZipReport {
        status: "ok",
        job: "create_mobile_full_sync_zip",
        timestamp: chrono::Utc::now().to_rfc3339(),
        zip_path: params.zip_output_path.display().to_string(),
        event_count,
        file_count,
        image_count,
        default_cut_count,
        total_size,
    })
}
