//! 未知のキーと順序を保つ JSON オブジェクトの入れ物。
//!
//! `event.json` は Python のパイプライン・Android アプリ・デスクトップが共有する。
//! どれかが追加したキーを他方が消さないよう、型付きの構造体にして未知キーを
//! 落とす代わりに、元のオブジェクトを保持したまま既知のキーを型付きで読み書きする。

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Record(Map<String, Value>);

impl Record {
    pub fn new() -> Self {
        Self(Map::new())
    }

    pub fn from_map(map: Map<String, Value>) -> Self {
        Self(map)
    }

    pub fn as_map(&self) -> &Map<String, Value> {
        &self.0
    }

    pub fn into_map(self) -> Map<String, Value> {
        self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }

    /// 文字列のときだけ返す（`null` や数値は `None`）。
    pub fn str(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(Value::as_str)
    }

    /// 文字列でなければ空文字。画面表示や検索用。
    pub fn text(&self, key: &str) -> &str {
        self.str(key).unwrap_or_default()
    }

    pub fn i64(&self, key: &str) -> Option<i64> {
        self.0.get(key).and_then(Value::as_i64)
    }

    pub fn f64(&self, key: &str) -> Option<f64> {
        self.0.get(key).and_then(Value::as_f64)
    }

    pub fn bool(&self, key: &str) -> Option<bool> {
        self.0.get(key).and_then(Value::as_bool)
    }

    pub fn array(&self, key: &str) -> Option<&Vec<Value>> {
        self.0.get(key).and_then(Value::as_array)
    }

    pub fn object(&self, key: &str) -> Option<&Map<String, Value>> {
        self.0.get(key).and_then(Value::as_object)
    }

    /// 既存のキーは位置を保ったまま値を置き換え、新しいキーは末尾へ足す。
    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        self.0.insert(key.to_string(), value.into());
    }

    /// 他のキーの順序を変えずに削除する。
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.0.shift_remove(key)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.0.get_mut(key)
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.0.clone())
    }
}

impl From<Map<String, Value>> for Record {
    fn from(map: Map<String, Value>) -> Self {
        Self(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn set_keeps_position_and_remove_keeps_order() {
        let mut record: Record = serde_json::from_value(json!({"a": 1, "b": 2, "c": 3})).unwrap();
        record.set("a", 10);
        record.set("d", 4);
        assert_eq!(
            record.keys().cloned().collect::<Vec<_>>(),
            ["a", "b", "c", "d"]
        );
        assert_eq!(record.remove("b"), Some(json!(2)));
        assert_eq!(record.keys().cloned().collect::<Vec<_>>(), ["a", "c", "d"]);
        assert_eq!(record.i64("a"), Some(10));
    }

    #[test]
    fn typed_getters_return_none_for_mismatched_types() {
        let record: Record =
            serde_json::from_value(json!({"s": "x", "n": null, "f": 0.5})).unwrap();
        assert_eq!(record.str("s"), Some("x"));
        assert_eq!(record.str("n"), None);
        assert_eq!(record.text("n"), "");
        assert_eq!(record.i64("f"), None);
        assert_eq!(record.f64("f"), Some(0.5));
    }
}
