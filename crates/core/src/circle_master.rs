//! サークルマスター（`circle_master.json`）。イベントをまたいで、お気に入り・ジャンル・
//! 標準カット（`default_cuts/NNNN.jpg`）を管理する。Android アプリとも共有する。
//!
//! 現行 `src/utils/circle_master.py` の規則（お気に入りの判定、標準カットの置換、
//! マージ）を引き継ぐ。未知のキーとエントリの順序は保持する。

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::error::{CoreError, CoreResult};
use crate::json;
use crate::record::Record;

/// 本来のカットが無いときの、おしながき画像による代用。
pub const CUT_KIND_SUBSTITUTE: &str = "oshinagaki_substitute";
/// 画像認識で確認した本来のカット。
pub const CUT_KIND_DEFAULT: &str = "default_cut";

#[derive(Debug, Clone, PartialEq, Default)]
pub struct CircleMaster {
    /// `circles` 以外のトップレベル（現状は無いが保持する）。
    top: Record,
    order: Vec<String>,
    circles: IndexMap<String, Record>,
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|float| float != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

impl CircleMaster {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_value(value: Value) -> CoreResult<Self> {
        let Value::Object(root) = value else {
            return Err(CoreError::InvalidDocument(
                "circle_master.json のルートはオブジェクトである必要があります".into(),
            ));
        };
        let mut master = Self::new();
        for (key, value) in root {
            if key == "circles" {
                let Value::Object(entries) = value else {
                    return Err(CoreError::InvalidDocument(
                        "circles がオブジェクトではありません".into(),
                    ));
                };
                for (name, entry) in entries {
                    let Value::Object(entry) = entry else {
                        return Err(CoreError::InvalidDocument(format!(
                            "circles[{name:?}] がオブジェクトではありません"
                        )));
                    };
                    master.circles.insert(name, Record::from_map(entry));
                }
            } else {
                master.top.set(&key, value);
            }
            master.order.push(key);
        }
        Ok(master)
    }

    pub fn parse(bytes: &[u8]) -> CoreResult<Self> {
        Self::from_value(json::parse_bytes(bytes)?)
    }

    pub fn to_value(&self) -> Value {
        let mut root = Map::new();
        let circles = || {
            Value::Object(
                self.circles
                    .iter()
                    .map(|(name, entry)| (name.clone(), entry.to_value()))
                    .collect(),
            )
        };
        for key in &self.order {
            if key == "circles" {
                root.insert(key.clone(), circles());
            } else if let Some(value) = self.top.get(key) {
                root.insert(key.clone(), value.clone());
            }
        }
        // 空のファイルから作った場合も `circles` は必ず出す（現行と同じ）。
        if !root.contains_key("circles") {
            root.insert("circles".into(), circles());
        }
        Value::Object(root)
    }

    pub fn len(&self) -> usize {
        self.circles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.circles.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&Record> {
        self.circles.get(name)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&String, &Record)> {
        self.circles.iter()
    }

    /// 無ければ既定の形（penname, favorite, genre, default_cut の順）で作る。
    fn ensure_entry(&mut self, name: &str) -> &mut Record {
        self.circles.entry(name.to_string()).or_insert_with(|| {
            let mut entry = Record::new();
            entry.set("penname", "");
            entry.set("favorite", false);
            entry.set("genre", "");
            entry.set("default_cut", Value::Null);
            entry
        })
    }

    // --- お気に入り ---

    /// サークル名、またはペンネームが、お気に入りのエントリと一致するか。
    pub fn is_favorite(&self, name: &str, penname: &str) -> bool {
        self.circles.iter().any(|(entry_name, entry)| {
            truthy(entry.get("favorite"))
                && ((!entry_name.is_empty() && !name.is_empty() && entry_name == name)
                    || (!penname.is_empty()
                        && !entry.text("penname").is_empty()
                        && entry.text("penname") == penname))
        })
    }

    pub fn set_favorite(&mut self, name: &str, penname: &str, flag: bool) {
        let entry = self.ensure_entry(name);
        entry.set("favorite", flag);
        if !penname.is_empty() && entry.text("penname").is_empty() {
            entry.set("penname", penname);
        }
    }

    /// 切り替えて新しい状態を返す。
    pub fn toggle_favorite(&mut self, name: &str, penname: &str) -> bool {
        let next = !self.is_favorite(name, penname);
        self.set_favorite(name, penname, next);
        next
    }

    /// お気に入りを外す。サークル名のエントリに加え、ペンネームで一致していたエントリも外す
    /// （`is_favorite` がペンネームでも一致するので、名前のエントリだけを外すと表示が戻らない）。
    pub fn clear_favorite(&mut self, name: &str, penname: &str) {
        for (entry_name, entry) in &mut self.circles {
            let same_name = !name.is_empty() && entry_name == name;
            let same_penname = !penname.is_empty()
                && !entry.text("penname").is_empty()
                && entry.text("penname") == penname;
            if (same_name || same_penname) && truthy(entry.get("favorite")) {
                entry.set("favorite", false);
            }
        }
    }

    pub fn favorites(&self) -> Vec<(&str, &str)> {
        self.circles
            .iter()
            .filter(|(_, entry)| truthy(entry.get("favorite")))
            .map(|(name, entry)| (name.as_str(), entry.text("penname")))
            .collect()
    }

    // --- ジャンル ---

    pub fn genre(&self, name: &str) -> Option<&str> {
        self.circles
            .get(name)
            .map(|entry| entry.text("genre"))
            .filter(|genre| !genre.is_empty())
    }

    pub fn set_genre(&mut self, name: &str, genre: &str) {
        self.ensure_entry(name).set("genre", genre);
    }

    // --- 標準カット ---

    /// 標準カットのファイル名（`default_cuts/` 内）。
    pub fn default_cut(&self, name: &str) -> Option<&str> {
        self.circles
            .get(name)
            .and_then(|entry| entry.str("default_cut"))
            .filter(|file| !file.is_empty())
    }

    /// 標準カットの種別。記録の無い旧データは `None`。
    pub fn default_cut_kind(&self, name: &str) -> Option<&str> {
        self.default_cut(name)?;
        self.circles
            .get(name)
            .and_then(|entry| entry.str("default_cut_kind"))
            .filter(|kind| !kind.is_empty())
    }

    /// 次の連番ファイル名（`NNNN.jpg`）。数字のファイル名の最大値 + 1。
    pub fn next_default_cut_filename(&self) -> String {
        let max = self
            .circles
            .values()
            .filter_map(|entry| entry.str("default_cut"))
            .filter_map(|file| {
                let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
                stem.parse::<i64>().ok()
            })
            .max()
            .unwrap_or(-1);
        format!("{:04}.jpg", max + 1)
    }

    /// この種別で標準カットを登録（または置換）してよいか。
    ///
    /// 未登録なら登録する。登録済みの代用画像と、出自の分からない旧データ（代用の
    /// 可能性がある）は、本来のカットで置き換える。本来のカットや代用画像は上書きしない。
    pub fn should_register_default_cut(&self, name: &str, kind: &str) -> bool {
        let Some(entry) = self.circles.get(name) else {
            return true;
        };
        if !truthy(entry.get("default_cut")) {
            return true;
        }
        kind == CUT_KIND_DEFAULT && entry.str("default_cut_kind") != Some(CUT_KIND_DEFAULT)
    }

    /// 画像ファイルをコピーした後に、エントリへ登録する。
    pub fn assign_default_cut(&mut self, name: &str, penname: &str, filename: &str, kind: &str) {
        let entry = self.ensure_entry(name);
        entry.set("default_cut", filename);
        entry.set("default_cut_kind", kind);
        if !penname.is_empty() && entry.text("penname").is_empty() {
            entry.set("penname", penname);
        }
    }

    // --- マージ ---

    /// 他の端末のデータを取り込む。変更したエントリ数を返す。
    ///
    /// - 無いエントリは丸ごと追加する。
    /// - お気に入りは OR。ジャンル・標準カット・ペンネームは、こちらが空のときだけ埋める。
    pub fn merge(&mut self, other: &CircleMaster) -> usize {
        let mut changed = 0;
        for (name, other_entry) in &other.circles {
            let Some(local) = self.circles.get_mut(name) else {
                self.circles.insert(name.clone(), other_entry.clone());
                changed += 1;
                continue;
            };
            let mut modified = false;
            if truthy(other_entry.get("favorite")) && !truthy(local.get("favorite")) {
                local.set("favorite", true);
                modified = true;
            }
            for key in ["genre", "default_cut", "penname"] {
                if !truthy(local.get(key))
                    && truthy(other_entry.get(key))
                    && let Some(value) = other_entry.get(key)
                {
                    local.set(key, value.clone());
                    modified = true;
                }
            }
            if modified {
                changed += 1;
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn master(value: Value) -> CircleMaster {
        CircleMaster::from_value(value).unwrap()
    }

    #[test]
    fn round_trip_preserves_entry_order_and_unknown_keys() {
        let value = json!({"circles": {
            "192": {"penname": "a", "favorite": true, "genre": "", "default_cut": null},
            "B": {"penname": "", "favorite": false, "genre": "漫画", "default_cut": "0001.jpg", "default_cut_kind": "default_cut", "x": 1}
        }, "version": 2});
        let parsed = master(value.clone());
        assert_eq!(parsed.to_value(), value);
        let order: Vec<_> = parsed.to_value()["circles"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(order, ["192", "B"]);
    }

    #[test]
    fn favorites_match_by_name_or_penname() {
        let mut master = master(json!({"circles": {
            "A": {"penname": "作者", "favorite": true},
            "B": {"penname": "別人", "favorite": false}
        }}));
        assert!(master.is_favorite("A", ""));
        assert!(master.is_favorite("別名", "作者"));
        assert!(!master.is_favorite("B", "別人"));
        assert!(!master.is_favorite("", ""));
        assert!(!master.toggle_favorite("A", ""));
        assert!(!master.is_favorite("A", ""));
        assert!(master.toggle_favorite("新規", "新規作者"));
        let entry = master.get("新規").unwrap();
        assert_eq!(
            entry.keys().cloned().collect::<Vec<_>>(),
            ["penname", "favorite", "genre", "default_cut"]
        );
        assert_eq!(entry.text("penname"), "新規作者");
    }

    #[test]
    fn clearing_a_favorite_also_clears_a_penname_match_so_the_flag_really_turns_off() {
        let mut master = master(json!({"circles": {
            "別名のサークル": {"penname": "さくら", "favorite": true, "genre": "", "default_cut": null},
            "今のサークル": {"penname": "", "favorite": false, "genre": "漫画", "default_cut": null}
        }}));
        // ペンネームが一致するので、名前が違ってもお気に入り扱い。
        assert!(master.is_favorite("今のサークル", "さくら"));
        master.clear_favorite("今のサークル", "さくら");
        assert!(!master.is_favorite("今のサークル", "さくら"));
        assert_eq!(
            master.genre("今のサークル"),
            Some("漫画"),
            "他の項目は変えない"
        );
        // 無関係なエントリは触らない。
        let mut other = self::master(json!({"circles": {"B": {"favorite": true}}}));
        other.clear_favorite("A", "");
        assert!(other.is_favorite("B", ""));
        // 付ける→トグルで外せる。
        let flag = master.toggle_favorite("新規", "");
        assert!(flag && master.is_favorite("新規", ""));
        master.clear_favorite("新規", "");
        assert!(!master.is_favorite("新規", ""));
    }

    #[test]
    fn next_filename_uses_max_numeric_stem() {
        let empty = CircleMaster::new();
        assert_eq!(empty.next_default_cut_filename(), "0000.jpg");
        let master = master(json!({"circles": {
            "A": {"default_cut": "0007.png"}, "B": {"default_cut": "abc.jpg"},
            "C": {"default_cut": null}, "D": {"default_cut": "0012.jpg"}
        }}));
        assert_eq!(master.next_default_cut_filename(), "0013.jpg");
    }

    #[test]
    fn default_cut_replacement_rules() {
        let master = master(json!({"circles": {
            "new": {"default_cut": null},
            "legacy": {"default_cut": "0001.jpg"},
            "substitute": {"default_cut": "0002.jpg", "default_cut_kind": "oshinagaki_substitute"},
            "real": {"default_cut": "0003.jpg", "default_cut_kind": "default_cut"}
        }}));
        for kind in [CUT_KIND_DEFAULT, CUT_KIND_SUBSTITUTE] {
            assert!(master.should_register_default_cut("unknown", kind));
            assert!(master.should_register_default_cut("new", kind));
            assert!(!master.should_register_default_cut("real", kind));
        }
        assert!(master.should_register_default_cut("legacy", CUT_KIND_DEFAULT));
        assert!(!master.should_register_default_cut("legacy", CUT_KIND_SUBSTITUTE));
        assert!(master.should_register_default_cut("substitute", CUT_KIND_DEFAULT));
        assert!(!master.should_register_default_cut("substitute", CUT_KIND_SUBSTITUTE));
        assert_eq!(master.default_cut_kind("legacy"), None);
        assert_eq!(master.default_cut_kind("real"), Some("default_cut"));
    }

    #[test]
    fn merge_is_or_for_favorite_and_fill_only_for_other_fields() {
        let mut local = master(json!({"circles": {
            "A": {"penname": "", "favorite": false, "genre": "漫画", "default_cut": null},
            "B": {"penname": "b", "favorite": true, "genre": "", "default_cut": "0001.jpg"}
        }}));
        let remote = master(json!({"circles": {
            "A": {"penname": "作者A", "favorite": true, "genre": "小説", "default_cut": "0009.jpg"},
            "B": {"penname": "x", "favorite": false, "genre": "音楽", "default_cut": "0002.jpg"},
            "C": {"penname": "c", "favorite": false, "genre": "", "default_cut": null}
        }}));
        assert_eq!(local.merge(&remote), 3);
        let a = local.get("A").unwrap();
        assert_eq!(a.text("penname"), "作者A");
        assert_eq!(a.bool("favorite"), Some(true));
        assert_eq!(a.text("genre"), "漫画");
        assert_eq!(a.text("default_cut"), "0009.jpg");
        let b = local.get("B").unwrap();
        assert_eq!(b.text("genre"), "音楽");
        assert_eq!(b.text("default_cut"), "0001.jpg");
        assert!(local.get("C").is_some());
        // 同じ内容を再度マージしても変化しない（冪等）。
        assert_eq!(local.merge(&remote), 0);
    }

    #[test]
    fn assign_records_kind_and_fills_penname_once() {
        let mut master = CircleMaster::new();
        master.assign_default_cut("A", "作者", "0000.jpg", CUT_KIND_DEFAULT);
        master.assign_default_cut("A", "別名", "0001.jpg", CUT_KIND_DEFAULT);
        let entry = master.get("A").unwrap();
        assert_eq!(entry.text("penname"), "作者");
        assert_eq!(entry.text("default_cut"), "0001.jpg");
        assert_eq!(master.genre("A"), None);
    }

    #[test]
    fn rejects_non_object_documents() {
        assert!(CircleMaster::from_value(json!([])).is_err());
        assert!(CircleMaster::from_value(json!({"circles": []})).is_err());
        assert!(CircleMaster::from_value(json!({"circles": {"a": 1}})).is_err());
    }
}
