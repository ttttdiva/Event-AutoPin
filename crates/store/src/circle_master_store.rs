//! `circle_master.json` と `default_cuts/`（標準カット画像）の保存。
//!
//! 現行 `CircleMasterManager` との違い: 読み込みに失敗したときに空のマスターへ
//! 差し替えない（そのまま保存して 725 件を消してしまう事故を防ぐ）。書込みは原子的で、
//! 既存の画像ファイルは上書きしない。

use std::fs;
use std::path::{Path, PathBuf};

use eap_core::circle_master::CircleMaster;
use eap_core::json::{JsonStyle, to_pretty_bytes};

use crate::atomic::write_atomic;
use crate::error::{IoContext, StoreError, StoreResult};
use crate::generations::{GenerationPolicy, snapshot_bytes};

#[derive(Debug, Clone)]
pub struct CircleMasterStore {
    json_path: PathBuf,
    cuts_dir: PathBuf,
}

/// 標準カットの登録要求。
#[derive(Debug, Clone, Copy)]
pub struct CutRegistration<'a> {
    pub circle_name: &'a str,
    pub penname: &'a str,
    pub image_path: &'a Path,
    /// `CUT_KIND_DEFAULT`（本来のカット）か `CUT_KIND_SUBSTITUTE`（おしながき代用）。
    pub kind: &'a str,
}

#[derive(Debug, Clone)]
pub struct LoadedCircleMaster {
    pub master: CircleMaster,
    /// 既存ファイルの書式（CRLF・末尾改行なし等）。保存時に同じ書式で書く。
    pub style: JsonStyle,
    /// ファイルが存在したか（無ければ空のマスター）。
    pub existed: bool,
}

impl CircleMasterStore {
    pub fn new(json_path: impl Into<PathBuf>, cuts_dir: impl Into<PathBuf>) -> Self {
        Self {
            json_path: json_path.into(),
            cuts_dir: cuts_dir.into(),
        }
    }

    pub fn json_path(&self) -> &Path {
        &self.json_path
    }

    pub fn cuts_dir(&self) -> &Path {
        &self.cuts_dir
    }

    pub fn load(&self) -> StoreResult<LoadedCircleMaster> {
        match fs::read(&self.json_path) {
            Ok(bytes) => Ok(LoadedCircleMaster {
                master: CircleMaster::parse(&bytes)?,
                style: JsonStyle::detect(&bytes),
                existed: true,
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(LoadedCircleMaster {
                master: CircleMaster::new(),
                style: JsonStyle::CIRCLE_MASTER,
                existed: false,
            }),
            Err(error) => Err(StoreError::io_at(
                "circle_master.json の読み込み",
                &self.json_path,
                error,
            )),
        }
    }

    /// 保存する。内容が変わらないときは書き込まない。`backup` があれば上書き前の内容を世代として残す。
    pub fn save(
        &self,
        master: &CircleMaster,
        style: JsonStyle,
        backup: Option<&GenerationPolicy>,
    ) -> StoreResult<bool> {
        let new_bytes = to_pretty_bytes(&master.to_value(), style);
        let original = match fs::read(&self.json_path) {
            Ok(bytes) => {
                CircleMaster::parse(&bytes)?;
                Some(bytes)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(StoreError::io_at("保存前の読み込み", &self.json_path, e)),
        };
        if original.as_deref() == Some(new_bytes.as_slice()) {
            return Ok(false);
        }
        if let (Some(policy), Some(bytes)) = (backup, original.as_deref()) {
            snapshot_bytes("circle_master", "json", bytes, policy)?;
        }
        write_atomic(&self.json_path, &new_bytes)?;
        Ok(true)
    }

    /// 標準カット画像の実体。ファイルが無ければ `None`。
    pub fn default_cut_path(&self, master: &CircleMaster, circle_name: &str) -> Option<PathBuf> {
        let file = master.default_cut(circle_name)?;
        // 参照は `default_cuts/` 直下のファイル名だけ。階層を含む値は無視する。
        if file.contains(['/', '\\']) || file == ".." {
            return None;
        }
        let path = self.cuts_dir.join(file);
        path.is_file().then_some(path)
    }

    /// 標準カットを `output_dir` へ `default_<ファイル名>` としてコピーする。
    pub fn copy_default_cut(
        &self,
        master: &CircleMaster,
        circle_name: &str,
        output_dir: &Path,
    ) -> StoreResult<Option<PathBuf>> {
        let Some(source) = self.default_cut_path(master, circle_name) else {
            return Ok(None);
        };
        let name = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let destination = output_dir.join(format!("default_{name}"));
        fs::copy(&source, &destination).at("標準カットのコピー", &destination)?;
        Ok(Some(destination))
    }

    /// 画像を標準カットとして登録する。登録した（または置き換えた）ときは `true`。
    ///
    /// 画像は連番名（`NNNN.jpg`）で `default_cuts/` へコピーし、既存のファイルは決して
    /// 上書きしない（マスターに載っていない未追跡の画像があっても衝突しない）。
    pub fn register_default_cut(
        &self,
        master: &mut CircleMaster,
        style: JsonStyle,
        request: &CutRegistration<'_>,
        backup: Option<&GenerationPolicy>,
    ) -> StoreResult<bool> {
        let CutRegistration {
            circle_name,
            penname,
            image_path,
            kind,
        } = *request;
        if !master.should_register_default_cut(circle_name, kind) {
            return Ok(false);
        }
        if !image_path.is_file() {
            return Ok(false);
        }
        fs::create_dir_all(&self.cuts_dir).at("default_cuts の作成", &self.cuts_dir)?;
        let mut filename = master.next_default_cut_filename();
        let mut number: u32 = filename
            .trim_end_matches(".jpg")
            .parse()
            .map_err(|_| StoreError::Invalid(format!("連番を解釈できません: {filename}")))?;
        while self.cuts_dir.join(&filename).exists() {
            number += 1;
            filename = format!("{number:04}.jpg");
        }
        let destination = self.cuts_dir.join(&filename);
        let mut source = fs::File::open(image_path).at("標準カットの読み込み", image_path)?;
        let mut staged = tempfile::NamedTempFile::new_in(&self.cuts_dir)
            .at("標準カットの準備", &self.cuts_dir)?;
        std::io::copy(&mut source, &mut staged).at("標準カットのコピー", &destination)?;
        staged
            .as_file()
            .sync_all()
            .at("標準カットの同期", &destination)?;
        staged
            .persist_noclobber(&destination)
            .map_err(|e| StoreError::io_at("標準カットの登録", &destination, e.error))?;
        let mut updated = master.clone();
        updated.assign_default_cut(circle_name, penname, &filename, kind);
        self.save(&updated, style, backup)?;
        *master = updated;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eap_core::circle_master::{CUT_KIND_DEFAULT, CUT_KIND_SUBSTITUTE};
    use eap_core::json::LineEnding;
    use serde_json::json;

    fn request<'a>(
        name: &'a str,
        penname: &'a str,
        image: &'a Path,
        kind: &'a str,
    ) -> CutRegistration<'a> {
        CutRegistration {
            circle_name: name,
            penname,
            image_path: image,
            kind,
        }
    }

    fn store(dir: &Path) -> CircleMasterStore {
        CircleMasterStore::new(dir.join("circle_master.json"), dir.join("default_cuts"))
    }

    #[test]
    fn missing_file_is_an_empty_master_but_corrupt_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let loaded = store.load().unwrap();
        assert!(!loaded.existed && loaded.master.is_empty());
        fs::write(store.json_path(), b"{broken").unwrap();
        assert!(store.load().is_err());
        // 壊れたファイルは読み込みで拒否するので、空で上書きされることはない。
        assert_eq!(fs::read(store.json_path()).unwrap(), b"{broken");
    }

    #[test]
    fn crlf_without_trailing_newline_is_preserved_and_unchanged_save_is_a_noop() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let value = json!({"circles": {"B": {"penname": "b", "favorite": true, "genre": "", "default_cut": null}}});
        let style = JsonStyle {
            line_ending: LineEnding::CrLf,
            trailing_newline: false,
        };
        fs::write(store.json_path(), to_pretty_bytes(&value, style)).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.style, style);
        assert!(!store.save(&loaded.master, loaded.style, None).unwrap());
        let mut master = loaded.master;
        master.set_genre("B", "漫画");
        assert!(store.save(&master, loaded.style, None).unwrap());
        assert_eq!(
            JsonStyle::detect(&fs::read(store.json_path()).unwrap()),
            style
        );
    }

    #[test]
    fn register_copies_with_next_number_and_never_overwrites_untracked_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        fs::create_dir_all(store.cuts_dir()).unwrap();
        // マスターに載っていない既存画像（未追跡）。
        fs::write(store.cuts_dir().join("0001.jpg"), b"untracked").unwrap();
        let source = dir.path().join("cut.jpg");
        fs::write(&source, b"new-image").unwrap();

        let mut master = CircleMaster::from_value(
            json!({"circles": {"X": {"penname": "", "favorite": false, "genre": "", "default_cut": "0000.jpg"}}}),
        )
        .unwrap();
        let style = JsonStyle::CIRCLE_MASTER;
        let missing = dir.path().join("none.jpg");
        assert!(
            store
                .register_default_cut(
                    &mut master,
                    style,
                    &request("Y", "作者", &source, CUT_KIND_DEFAULT),
                    None
                )
                .unwrap()
        );
        assert_eq!(master.default_cut("Y"), Some("0002.jpg"));
        assert_eq!(
            fs::read(store.cuts_dir().join("0001.jpg")).unwrap(),
            b"untracked"
        );
        assert_eq!(
            fs::read(store.cuts_dir().join("0002.jpg")).unwrap(),
            b"new-image"
        );
        assert!(store.load().unwrap().master.get("Y").is_some());

        // 本来のカットは代用では置き換えない。
        assert!(
            !store
                .register_default_cut(
                    &mut master,
                    style,
                    &request("Y", "", &source, CUT_KIND_SUBSTITUTE),
                    None
                )
                .unwrap()
        );
        // 画像が無ければ登録しない。
        assert!(
            !store
                .register_default_cut(
                    &mut master,
                    style,
                    &request("Z", "", &missing, CUT_KIND_DEFAULT),
                    None
                )
                .unwrap()
        );
    }

    #[test]
    fn default_cut_path_rejects_paths_outside_the_cuts_dir() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        fs::create_dir_all(store.cuts_dir()).unwrap();
        fs::write(store.cuts_dir().join("0001.jpg"), b"x").unwrap();
        fs::write(dir.path().join("secret.txt"), b"s").unwrap();
        let master = CircleMaster::from_value(json!({"circles": {
            "ok": {"default_cut": "0001.jpg"},
            "up": {"default_cut": "../secret.txt"},
            "abs": {"default_cut": concat!("C:", r"\fixture\outside.jpg")},
            "missing": {"default_cut": "0099.jpg"}
        }}))
        .unwrap();
        assert!(store.default_cut_path(&master, "ok").is_some());
        for name in ["up", "abs", "missing", "unknown"] {
            assert!(store.default_cut_path(&master, name).is_none(), "{name}");
        }
        let out = dir.path().join("out");
        fs::create_dir_all(&out).unwrap();
        let copied = store
            .copy_default_cut(&master, "ok", &out)
            .unwrap()
            .unwrap();
        assert!(copied.ends_with("default_0001.jpg"));
    }

    #[test]
    fn save_keeps_a_generation_backup() {
        let dir = tempfile::tempdir().unwrap();
        let backups = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let mut master = CircleMaster::new();
        store.save(&master, JsonStyle::CIRCLE_MASTER, None).unwrap();
        let original = fs::read(store.json_path()).unwrap();
        master.set_favorite("A", "", true);
        let policy = GenerationPolicy::new(backups.path(), 3);
        store
            .save(&master, JsonStyle::CIRCLE_MASTER, Some(&policy))
            .unwrap();
        let kept =
            crate::generations::list_generations(&backups.path().join("circle_master")).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read(&kept[0]).unwrap(), original);
    }
}
