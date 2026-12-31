//! イベントの識別子とハッシュ。Android アプリへの同期（`asset_manifest.json`・`sync_bundle.json`）が
//! 使う値で、現行の Python（`desktop_bridge.py`）と同じ値を返さなければ端末側で別イベント扱いになる。

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::json::{python_float_repr, to_canonical_bytes};

/// `_EVENT_UID_NAMESPACE`（現行の Python と同じ UUID）。
const EVENT_UID_NAMESPACE: Uuid = Uuid::from_u128(0x3f0f71f7_5f07_4e5c_9ad9_8f2f9a5f1c4a);

pub fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

/// Python の `str(scalar)`（JSON のスカラーだけ。コンテナは呼び出し側で除外する）。
fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => match number.as_i64() {
            Some(int) => int.to_string(),
            None => match number.as_u64() {
                Some(uint) => uint.to_string(),
                None => number.as_f64().map(python_float_repr).unwrap_or_default(),
            },
        },
        Value::Null => "None".to_string(),
        other => String::from_utf8(to_canonical_bytes(other)).unwrap_or_default(),
    }
}

fn explicit_candidate(object: &Map<String, Value>, keys: &[&str]) -> Option<Option<String>> {
    for key in keys {
        let Some(candidate) = object.get(*key) else {
            continue;
        };
        let empty = candidate.is_null() || candidate.as_str() == Some("");
        if empty || candidate.is_array() || candidate.is_object() {
            continue;
        }
        let text = python_str(candidate).trim().to_string();
        // 現行の実装と同じく、最初に見つかった候補が空白だけなら探索を打ち切る。
        return Some((!text.is_empty()).then_some(text));
    }
    None
}

/// 明示的な ID を探す。サークルや頒布物の `id` を取り違えないよう、探す場所を限定する。
pub fn first_event_identifier(root: &Value) -> Option<String> {
    let root = root.as_object()?;
    if let Some(found) = explicit_candidate(
        root,
        &[
            "event_uid",
            "event_id",
            "event_uuid",
            "stable_event_uid",
            "stable_uid",
            "uuid",
        ],
    ) {
        return found;
    }
    if let Some(event) = root.get("event").and_then(Value::as_object)
        && let Some(found) = explicit_candidate(
            event,
            &[
                "event_uid",
                "event_id",
                "event_uuid",
                "stable_uid",
                "uuid",
                "id",
            ],
        )
    {
        return found;
    }
    if let Some(metadata) = root.get("metadata").and_then(Value::as_object)
        && let Some(found) = explicit_candidate(
            metadata,
            &["event_uid", "event_id", "event_uuid", "stable_uid", "uuid"],
        )
    {
        return found;
    }
    None
}

/// 40・48・モバイルで共通に使うイベント UID。48 の通知やモバイル同期が記録する
/// 明示 ID（`assign_event_uid` / `export` / `locate` と同じ値）を優先し、どこにも
/// 無いときは `assign_event_uid` と同じ `ev_<16桁>`（ディレクトリ名から決まる）に
/// 落とす。連携の照合はこの値で行う。
pub fn catalog_event_uid(root: &Value, dir_name: &str) -> String {
    first_event_identifier(root)
        .unwrap_or_else(|| format!("ev_{}", &sha256_hex(dir_name.as_bytes())[..16]))
}

/// スラッグ（ディレクトリ名）に依存しない決定的な UID。ディレクトリ名を変えても
/// モバイル側のイベントキーが変わらない。
pub fn stable_event_uid(root: &Value) -> String {
    let seed = match first_event_identifier(root) {
        Some(explicit) => json!({"kind": "explicit", "value": explicit}),
        None => {
            let empty = Map::new();
            let event = root
                .get("event")
                .and_then(Value::as_object)
                .unwrap_or(&empty);
            let mut urls: Vec<String> = Vec::new();
            for key in ["url", "event_url", "source_url"] {
                if let Some(text) = event.get(key).and_then(Value::as_str)
                    && !text.trim().is_empty()
                {
                    urls.push(text.trim().to_string());
                }
            }
            for key in ["urls", "event_urls", "source_urls"] {
                match event.get(key) {
                    Some(Value::String(text)) if !text.trim().is_empty() => {
                        urls.push(text.trim().to_string());
                    }
                    Some(Value::Array(items)) => {
                        for item in items {
                            let text = python_str(item).trim().to_string();
                            if !text.is_empty() {
                                urls.push(text);
                            }
                        }
                    }
                    _ => {}
                }
            }
            urls.sort();
            urls.dedup();
            let field = |key: &str| event.get(key).cloned().unwrap_or(Value::Null);
            let identity = json!({
                "url": urls,
                "date": field("date"),
                "name": field("name"),
                "venue": field("venue"),
                "organizer": field("organizer"),
                "created_at": field("created_at"),
            });
            let has_signal = identity.as_object().is_some_and(|object| {
                object.values().any(|value| {
                    !(value.is_null()
                        || value.as_str() == Some("")
                        || value.as_array().is_some_and(Vec::is_empty)
                        || value.as_object().is_some_and(Map::is_empty))
                })
            });
            if has_signal {
                json!({"kind": "identity", "value": identity})
            } else {
                json!({"kind": "content", "value": root})
            }
        }
    };
    Uuid::new_v5(&EVENT_UID_NAMESPACE, &to_canonical_bytes(&seed))
        .simple()
        .to_string()
}

/// イベントディレクトリ内のファイル 1 件（`asset_manifest.json` の `assets[]`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetEntry {
    /// `/` 区切りの相対パス。
    pub path: String,
    pub algorithm: String,
    pub hash: String,
    pub size: u64,
}

impl AssetEntry {
    pub fn sha256(path: impl Into<String>, hash: impl Into<String>, size: u64) -> Self {
        Self {
            path: path.into(),
            algorithm: "sha256".into(),
            hash: hash.into(),
            size,
        }
    }

    fn to_value(&self) -> Value {
        json!({
            "path": self.path,
            "algorithm": self.algorithm,
            "hash": self.hash,
            "size": self.size,
        })
    }
}

fn sorted_asset_values(entries: &[AssetEntry]) -> Vec<Value> {
    let mut sorted: Vec<&AssetEntry> = entries.iter().collect();
    // Python の sorted() は安定ソート（同じパスは入力順）。
    sorted.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
    sorted.into_iter().map(AssetEntry::to_value).collect()
}

/// ソート済みの（パス・内容）一覧のハッシュ。
pub fn asset_set_hash(entries: &[AssetEntry]) -> String {
    sha256_hex(&to_canonical_bytes(&Value::Array(sorted_asset_values(
        entries,
    ))))
}

/// イベント JSON（未知フィールドを含む）と、渡されたときはアセットのハッシュ。
/// JSON の整形・キー順が違っても同じ値になる。
pub fn event_content_hash(event_data: &Value, assets: Option<&[AssetEntry]>) -> String {
    match assets {
        None => sha256_hex(&to_canonical_bytes(event_data)),
        Some(entries) => {
            let payload = json!({
                "event": event_data,
                "assets": sorted_asset_values(entries),
            });
            sha256_hex(&to_canonical_bytes(&payload))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_identifier_is_used_verbatim() {
        let root = json!({"event_uid": "  abc-123 ", "event": {"name": "x"}});
        assert_eq!(first_event_identifier(&root).as_deref(), Some("abc-123"));
        let nested = json!({"event": {"id": 42}});
        assert_eq!(first_event_identifier(&nested).as_deref(), Some("42"));
        // 頒布物・サークルの id は無視する。
        let circle_only = json!({"circles": [{"id": "x"}], "event": {}});
        assert_eq!(first_event_identifier(&circle_only), None);
        // ルートに id があってもイベント ID とはみなさない。
        assert_eq!(first_event_identifier(&json!({"id": "root"})), None);
    }

    #[test]
    fn whitespace_only_identifier_stops_the_search() {
        let root = json!({"event_uid": "   ", "event_id": "fallback"});
        assert_eq!(first_event_identifier(&root), None);
    }

    // 期待値は現行の Python（desktop_bridge._stable_event_uid）で生成した値。
    // `scripts/migration/snapshot_event_data.py` が同じ手順で実データ全件と照合する。
    #[test]
    fn derived_uid_matches_python_golden_values() {
        let identity = json!({"event": {
            "name": "コトノハ祭", "date": "2026-12-01", "venue": "東京",
            "url": "https://example.com/a", "event_urls": ["https://example.com/b", "https://example.com/a"],
            "created_at": "2026-01-01T00:00:00"
        }});
        assert_eq!(
            stable_event_uid(&identity),
            "99d36c02266e5726b88c144de66423ec"
        );
        assert_eq!(
            stable_event_uid(&json!({"event": {"event_uid": "fixed"}})),
            "2cc6be66fe015a85bbe86abad0eaa9b1"
        );
        assert_eq!(
            stable_event_uid(&json!({"circles": [{"name": "x", "w": 0.5}]})),
            "36eeff0b4bb65b2795c02dc39455c79c"
        );
    }

    #[test]
    fn uid_is_independent_of_url_order_and_duplicates() {
        let first = json!({"event": {"name": "n", "event_urls": ["b", "a", "a"]}});
        let second = json!({"event": {"name": "n", "event_urls": ["a", "b"]}});
        assert_eq!(stable_event_uid(&first), stable_event_uid(&second));
    }

    // 連携で使う UID は、48 の通知・モバイル同期・`assign_event_uid` が記録する
    // 明示 ID と同じ値でなければ照合が一致しない。無いときだけ
    // `assign_event_uid` と同じ `ev_<16桁>` に落とす。
    #[test]
    fn catalog_uid_prefers_the_explicit_identifier_used_by_sync_and_provenance() {
        let explicit =
            json!({"event_uid": "0d0230455ec44845a44778eb2993fa7c", "event": {"name": "n"}});
        assert_eq!(
            catalog_event_uid(&explicit, "dir-a"),
            "0d0230455ec44845a44778eb2993fa7c"
        );
        assert_ne!(
            catalog_event_uid(&explicit, "dir-a"),
            stable_event_uid(&explicit)
        );
        let nested = json!({"event": {"event_id": "ev_0123456789abcdef"}});
        assert_eq!(catalog_event_uid(&nested, "dir-b"), "ev_0123456789abcdef");
        let bare = json!({"event": {"name": "n", "date": "2027-01-24", "venue": "v"}});
        assert_eq!(
            catalog_event_uid(&bare, "yukari-3"),
            format!("ev_{}", &sha256_hex(b"yukari-3")[..16])
        );
        assert_ne!(
            catalog_event_uid(&bare, "yukari-3"),
            stable_event_uid(&bare)
        );
        // 同じディレクトリ名なら常に同じ値（再送・再表示で変わらない）。
        assert_eq!(
            catalog_event_uid(&bare, "yukari-3"),
            catalog_event_uid(&bare, "yukari-3")
        );
    }

    #[test]
    fn content_hash_ignores_formatting_and_key_order_but_not_assets() {
        let left: Value = serde_json::from_str(r#"{"b": 1, "a": [1, 2]}"#).unwrap();
        let right: Value = serde_json::from_str("{ \"a\" : [1,2],\n \"b\":1 }").unwrap();
        assert_eq!(
            event_content_hash(&left, None),
            event_content_hash(&right, None)
        );
        let asset = AssetEntry::sha256("circles/a.jpg", "00", 3);
        let with = event_content_hash(&left, Some(std::slice::from_ref(&asset)));
        assert_ne!(with, event_content_hash(&left, None));
        let changed = AssetEntry::sha256("circles/a.jpg", "01", 3);
        assert_ne!(with, event_content_hash(&left, Some(&[changed])));
    }

    #[test]
    fn asset_set_hash_is_order_independent() {
        let a = AssetEntry::sha256("a.jpg", "11", 1);
        let b = AssetEntry::sha256("b.jpg", "22", 2);
        assert_eq!(
            asset_set_hash(&[a.clone(), b.clone()]),
            asset_set_hash(&[b, a])
        );
    }
}
