//! イベント文書（`events/<名前_日付_接尾辞>/event.json`）のドメイン型。
//!
//! ルートは `event` / `circles` / `metadata` と、同期用の付帯キー（`event_uid` 等）。
//! すべての階層で未知のキーとキー順を保持し、読み込んで書き戻しても内容を変えない。

use std::ops::{Deref, DerefMut};

use serde_json::{Map, Value};

use crate::error::{CoreError, CoreResult};
use crate::json::{self, JsonStyle};
use crate::pin::Pin;
use crate::purchase::{ABSENT_PRIORITY_COLOR, PurchaseStatus, StatusCounts, effective_item_status};
use crate::record::Record;

/// サークル（`circles[]` の 1 件）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Circle(Record);

impl Deref for Circle {
    type Target = Record;
    fn deref(&self) -> &Record {
        &self.0
    }
}

impl DerefMut for Circle {
    fn deref_mut(&mut self) -> &mut Record {
        &mut self.0
    }
}

impl From<Record> for Circle {
    fn from(record: Record) -> Self {
        Self(record)
    }
}

/// 頒布物（`circle.items[]` の 1 件）の読み取りビュー。
#[derive(Debug, Clone, Copy)]
pub struct ItemRef<'a> {
    pub index: usize,
    value: &'a Value,
}

impl<'a> ItemRef<'a> {
    fn field(&self, key: &str) -> Option<&'a Value> {
        self.value.as_object().and_then(|object| object.get(key))
    }

    /// 旧形式（文字列だけの配列）も名前として読む。
    pub fn name(&self) -> &'a str {
        match self.value {
            Value::String(text) => text.as_str(),
            _ => self
                .field("name")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        }
    }

    pub fn price(&self) -> Option<i64> {
        self.field("price").and_then(Value::as_i64)
    }

    pub fn checked_raw(&self) -> Option<&'a Value> {
        self.field("checked")
    }

    pub fn raw(&self) -> &'a Value {
        self.value
    }
}

impl Circle {
    pub fn name(&self) -> &str {
        self.text("name")
    }

    pub fn penname(&self) -> &str {
        self.text("penname")
    }

    pub fn space(&self) -> &str {
        self.text("space")
    }

    pub fn hall(&self) -> &str {
        self.text("hall")
    }

    /// `pin_x` と `pin_y` の両方が数値のときだけピンがある。
    pub fn pin(&self) -> Option<Pin> {
        let (x, y) = (self.f64("pin_x")?, self.f64("pin_y")?);
        Some(Pin { x, y })
    }

    pub fn set_pin(&mut self, pin: Pin) {
        self.set("pin_x", pin.x);
        self.set("pin_y", pin.y);
    }

    /// ピンを外す（座標キーは `null` で残す。既存データと同じ形）。
    pub fn clear_pin(&mut self) {
        self.set("pin_x", Value::Null);
        self.set("pin_y", Value::Null);
    }

    pub fn map_number(&self) -> Option<i64> {
        self.i64("map_number")
    }

    /// サークル自体の購入状態。
    pub fn status(&self) -> PurchaseStatus {
        PurchaseStatus::from_value(self.get("checked"))
    }

    pub fn set_status(&mut self, status: PurchaseStatus) {
        self.set("checked", status.code());
    }

    pub fn priority_color(&self) -> Option<i64> {
        self.i64("priority_color")
    }

    pub fn is_absent(&self) -> bool {
        match self.get("absence_status") {
            None | Some(Value::Null) => false,
            Some(Value::String(text)) => !text.is_empty(),
            Some(Value::Bool(flag)) => *flag,
            Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
            Some(_) => true,
        }
    }

    /// 欠席なら優先色は常に低。
    pub fn effective_priority(&self) -> i64 {
        if self.is_absent() {
            ABSENT_PRIORITY_COLOR
        } else {
            self.priority_color().unwrap_or(ABSENT_PRIORITY_COLOR)
        }
    }

    /// 欠席にすると優先色は低へ。解除しても元の優先度には戻さない。
    pub fn set_absent(&mut self, absent: bool) {
        let was_absent = self.is_absent();
        self.set(
            "absence_status",
            if absent {
                Value::from("absent")
            } else {
                Value::Null
            },
        );
        if absent || was_absent {
            self.set("priority_color", ABSENT_PRIORITY_COLOR);
        }
    }

    pub fn items(&self) -> impl Iterator<Item = ItemRef<'_>> {
        self.array("items")
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, value)| ItemRef { index, value })
    }

    pub fn item_count(&self) -> usize {
        self.array("items").map_or(0, Vec::len)
    }

    pub fn item_status(&self, item: &ItemRef<'_>) -> PurchaseStatus {
        effective_item_status(item.checked_raw(), self.get("checked"))
    }

    /// 頒布物の購入状態を書く。頒布物がオブジェクトでなければ `InvalidValue`。
    pub fn set_item_status(&mut self, index: usize, status: PurchaseStatus) -> CoreResult<()> {
        let item = self
            .get_mut("items")
            .and_then(Value::as_array_mut)
            .and_then(|items| items.get_mut(index))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| CoreError::InvalidValue(format!("items[{index}] がありません")))?;
        item.insert("checked".to_string(), Value::from(status.code()));
        Ok(())
    }

    /// 頒布物の 1 項目を編集する。ほかの項目（`checked`・`image` など）と未知のキーは変えない。
    /// 旧形式（名前だけの文字列）は、編集時にオブジェクトへ移す。
    pub fn set_item_field(&mut self, index: usize, field: ItemField, text: &str) -> CoreResult<()> {
        let value = match field {
            ItemField::Name => {
                let name = text.trim();
                if name.is_empty() {
                    return Err(CoreError::InvalidValue("頒布物名を入力してください".into()));
                }
                Value::from(name)
            }
            ItemField::Price => match text.trim() {
                "" => Value::Null,
                price => {
                    let price: i64 = price.parse().map_err(|_| {
                        CoreError::InvalidValue("価格は整数で入力してください".into())
                    })?;
                    if price < 0 {
                        return Err(CoreError::InvalidValue(
                            "価格は0以上で入力してください".into(),
                        ));
                    }
                    Value::from(price)
                }
            },
            ItemField::Description => Value::from(text),
            ItemField::Type => Value::from(text.trim()),
        };
        let slot = self
            .get_mut("items")
            .and_then(Value::as_array_mut)
            .and_then(|items| items.get_mut(index))
            .ok_or_else(|| CoreError::InvalidValue(format!("items[{index}] がありません")))?;
        if let Value::String(name) = slot {
            let mut object = Map::new();
            object.insert("name".to_string(), Value::from(name.as_str()));
            *slot = Value::Object(object);
        }
        let object = slot
            .as_object_mut()
            .ok_or_else(|| CoreError::InvalidValue(format!("items[{index}] を編集できません")))?;
        object.insert(field.key().to_string(), value);
        Ok(())
    }

    /// 頒布物を `from` から `to` の位置へ動かす（並び替え）。ほかの項目の相対順は変わらない。
    pub fn move_item(&mut self, from: usize, to: usize) -> CoreResult<()> {
        let items = self
            .get_mut("items")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| CoreError::InvalidValue("頒布物がありません".into()))?;
        if from >= items.len() || to >= items.len() {
            return Err(CoreError::InvalidValue(format!(
                "頒布物の位置が範囲外です（{from} → {to} / {} 件）",
                items.len()
            )));
        }
        if from != to {
            let moved = items.remove(from);
            items.insert(to, moved);
        }
        Ok(())
    }
}

/// 編集できる頒布物の項目。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemField {
    Name,
    Price,
    Description,
    Type,
}

impl ItemField {
    pub fn key(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Price => "price",
            Self::Description => "description",
            Self::Type => "type",
        }
    }
}

/// `event.json` 全体。
#[derive(Debug, Clone, PartialEq)]
pub struct EventDocument {
    /// 読み込んだトップレベルのキー順。新しく足したキーは末尾。
    order: Vec<String>,
    event: Record,
    circles: Vec<Circle>,
    metadata: Record,
    /// `event_uid` など、`event`・`circles`・`metadata` 以外のトップレベル。
    extra: Record,
}

impl EventDocument {
    pub fn new(event: Record) -> Self {
        Self {
            order: vec!["event".into(), "circles".into(), "metadata".into()],
            event,
            circles: Vec::new(),
            metadata: Record::new(),
            extra: Record::new(),
        }
    }

    pub fn from_value(value: Value) -> CoreResult<Self> {
        let Value::Object(root) = value else {
            return Err(CoreError::InvalidDocument(
                "event.json のルートはオブジェクトである必要があります".into(),
            ));
        };
        let mut document = Self {
            order: Vec::with_capacity(root.len()),
            event: Record::new(),
            circles: Vec::new(),
            metadata: Record::new(),
            extra: Record::new(),
        };
        for (key, value) in root {
            match (key.as_str(), value) {
                ("event", Value::Object(map)) => document.event = Record::from_map(map),
                ("metadata", Value::Object(map)) => document.metadata = Record::from_map(map),
                ("circles", Value::Array(items)) => {
                    for (index, item) in items.into_iter().enumerate() {
                        match item {
                            Value::Object(map) => {
                                document.circles.push(Circle(Record::from_map(map)))
                            }
                            _ => {
                                return Err(CoreError::InvalidDocument(format!(
                                    "circles[{index}] がオブジェクトではありません"
                                )));
                            }
                        }
                    }
                }
                ("event" | "metadata", _) => {
                    return Err(CoreError::InvalidDocument(format!(
                        "{key} がオブジェクトではありません"
                    )));
                }
                ("circles", _) => {
                    return Err(CoreError::InvalidDocument(
                        "circles が配列ではありません".into(),
                    ));
                }
                (_, value) => document.extra.set(&key, value),
            }
            document.order.push(key);
        }
        Ok(document)
    }

    pub fn parse(bytes: &[u8]) -> CoreResult<Self> {
        Self::from_value(json::parse_bytes(bytes)?)
    }

    /// キー順を保ったまま JSON 値へ戻す。
    pub fn to_value(&self) -> Value {
        let mut root = Map::with_capacity(self.order.len() + 3);
        for key in &self.order {
            let value = match key.as_str() {
                "event" => self.event.to_value(),
                "metadata" => self.metadata.to_value(),
                "circles" => Value::Array(
                    self.circles
                        .iter()
                        .map(|circle| circle.to_value())
                        .collect(),
                ),
                other => match self.extra.get(other) {
                    Some(value) => value.clone(),
                    None => continue,
                },
            };
            root.insert(key.clone(), value);
        }
        for (key, value) in self.extra.as_map() {
            if !root.contains_key(key) {
                root.insert(key.clone(), value.clone());
            }
        }
        Value::Object(root)
    }

    /// `json.dump(ensure_ascii=False, indent=2)` と同じ書式のバイト列。
    pub fn to_bytes(&self, style: JsonStyle) -> Vec<u8> {
        json::to_pretty_bytes(&self.to_value(), style)
    }

    pub fn event(&self) -> &Record {
        &self.event
    }

    pub fn event_mut(&mut self) -> &mut Record {
        self.touch("event");
        &mut self.event
    }

    pub fn metadata(&self) -> &Record {
        &self.metadata
    }

    pub fn metadata_mut(&mut self) -> &mut Record {
        self.touch("metadata");
        &mut self.metadata
    }

    pub fn circles(&self) -> &[Circle] {
        &self.circles
    }

    pub fn circles_mut(&mut self) -> &mut Vec<Circle> {
        self.touch("circles");
        &mut self.circles
    }

    /// `event_uid` などトップレベルの付帯キー。
    pub fn extra(&self) -> &Record {
        &self.extra
    }

    pub fn extra_mut(&mut self) -> &mut Record {
        &mut self.extra
    }

    pub fn event_name(&self) -> &str {
        self.event.text("name")
    }

    pub fn event_date(&self) -> &str {
        self.event.text("date")
    }

    pub fn summary(&self) -> DocumentSummary {
        let mut summary = DocumentSummary::default();
        for circle in &self.circles {
            summary.circles += 1;
            summary.circle_status.add(circle.status());
            if circle.pin().is_some() {
                summary.pins += 1;
            }
            for item in circle.items() {
                summary.items += 1;
                summary.item_status.add(circle.item_status(&item));
            }
        }
        summary
    }

    fn touch(&mut self, key: &str) {
        if !self.order.iter().any(|existing| existing == key) {
            self.order.push(key.to_string());
        }
    }
}

/// 件数の集計（照合・一覧表示用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DocumentSummary {
    pub circles: usize,
    pub items: usize,
    pub pins: usize,
    pub circle_status: StatusCounts,
    pub item_status: StatusCounts,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::LineEnding;
    use serde_json::json;

    fn sample() -> Value {
        json!({
            "event": {"name": "テストイベント", "date": "2026-12-01", "unknown_event_key": {"a": [1, 2]}},
            "circles": [
                {"name": "A", "zzz": 1, "checked": 1, "pin_x": 0.25, "pin_y": 0.75,
                 "items": [{"name": "新刊", "price": 500, "checked": 2, "extra": true}, {"name": "既刊"}, "旧形式"]},
                {"name": "B", "checked": 3, "pin_x": null, "pin_y": null, "items": []}
            ],
            "metadata": {"format_version": "3.0"},
            "event_uid": "abc",
            "slug": "test"
        })
    }

    #[test]
    fn round_trip_preserves_unknown_keys_and_order() {
        let document = EventDocument::from_value(sample()).unwrap();
        let bytes = document.to_bytes(JsonStyle::EVENT);
        let again = EventDocument::parse(&bytes).unwrap();
        assert_eq!(again.to_value(), sample());
        let top: Vec<_> = again
            .to_value()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(top, ["event", "circles", "metadata", "event_uid", "slug"]);
        assert_eq!(
            again.circles()[0].keys().cloned().collect::<Vec<_>>()[..3],
            ["name", "zzz", "checked"]
        );
        assert_eq!(
            document.to_bytes(JsonStyle::EVENT),
            again.to_bytes(JsonStyle::EVENT)
        );
    }

    #[test]
    fn summary_counts_effective_item_status() {
        let summary = EventDocument::from_value(sample()).unwrap().summary();
        assert_eq!(summary.circles, 2);
        assert_eq!(summary.items, 3);
        assert_eq!(summary.pins, 1);
        // 新刊=2（頒布物の値）、既刊・旧形式=サークルの 1 を継承。
        assert_eq!(summary.item_status.get(PurchaseStatus::CouldntBuy), 1);
        assert_eq!(summary.item_status.get(PurchaseStatus::Bought), 2);
        assert_eq!(summary.circle_status.get(PurchaseStatus::Skipped), 1);
    }

    #[test]
    fn edits_keep_other_keys_intact() {
        let mut document = EventDocument::from_value(sample()).unwrap();
        let circles = document.circles_mut();
        circles[1].set_pin(Pin::new(0.5, 0.5).unwrap());
        circles[1]
            .set_item_status(0, PurchaseStatus::Bought)
            .unwrap_err();
        circles[0]
            .set_item_status(1, PurchaseStatus::Bought)
            .unwrap();
        circles[0].set_absent(true);
        document.event_mut().set("memo", "メモ");
        let value = document.to_value();
        assert_eq!(value["circles"][1]["pin_x"], 0.5);
        assert_eq!(
            value["circles"][0]["items"][1],
            json!({"name": "既刊", "checked": 1})
        );
        assert_eq!(value["circles"][0]["priority_color"], 5);
        assert_eq!(value["circles"][0]["absence_status"], "absent");
        assert_eq!(value["event"]["unknown_event_key"], json!({"a": [1, 2]}));
        assert_eq!(value["event"]["memo"], "メモ");
        assert_eq!(value["event_uid"], "abc");
    }

    #[test]
    fn absence_forces_low_priority_and_release_keeps_it() {
        let mut circle = Circle::from(
            serde_json::from_value::<Record>(json!({"name": "C", "priority_color": 15})).unwrap(),
        );
        assert_eq!(circle.effective_priority(), 15);
        circle.set_absent(true);
        assert!(circle.is_absent());
        assert_eq!(circle.effective_priority(), 5);
        circle.set_absent(false);
        assert!(!circle.is_absent());
        assert_eq!(circle.priority_color(), Some(5));
        // 欠席だったことのないサークルを「解除」しても優先度は変わらない。
        let mut other =
            Circle::from(serde_json::from_value::<Record>(json!({"priority_color": 10})).unwrap());
        other.set_absent(false);
        assert_eq!(other.priority_color(), Some(10));
    }

    fn circle_with_items() -> Circle {
        Circle::from(
            serde_json::from_value::<Record>(json!({
                "name": "C", "checked": 1,
                "items": [
                    {"name": "新刊", "price": 500, "checked": 2, "extra": true, "image": "items/a.png"},
                    {"name": "既刊", "type": "本"},
                    "旧形式"
                ]
            }))
            .unwrap(),
        )
    }

    fn item_names(circle: &Circle) -> Vec<String> {
        circle.items().map(|item| item.name().to_string()).collect()
    }

    #[test]
    fn item_fields_are_edited_in_place_without_losing_other_keys() {
        let mut circle = circle_with_items();
        circle
            .set_item_field(0, ItemField::Name, "  新刊セット ")
            .unwrap();
        circle.set_item_field(0, ItemField::Price, "700").unwrap();
        circle.set_item_field(0, ItemField::Type, " 新刊 ").unwrap();
        circle
            .set_item_field(0, ItemField::Description, "会場限定 ")
            .unwrap();
        let item = circle.array("items").unwrap()[0]
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(item["name"], "新刊セット");
        assert_eq!(item["price"], 700);
        assert_eq!(item["type"], "新刊");
        assert_eq!(
            item["description"], "会場限定 ",
            "メモは空白を含めそのまま保つ"
        );
        assert_eq!(item["checked"], 2, "購入状態は変わらない");
        assert_eq!(item["extra"], true, "未知のキーは残る");
        assert_eq!(item["image"], "items/a.png");
        // 価格を空にすると未定（null）。他の項目は変わらない。
        circle.set_item_field(0, ItemField::Price, "").unwrap();
        assert!(circle.array("items").unwrap()[0]["price"].is_null());
        assert_eq!(circle.items().next().unwrap().price(), None);
        // サークル自体の購入状態も変わらない。
        assert_eq!(circle.status(), PurchaseStatus::Bought);
    }

    #[test]
    fn legacy_string_item_becomes_an_object_only_when_edited() {
        let mut circle = circle_with_items();
        assert_eq!(item_names(&circle)[2], "旧形式");
        circle.set_item_field(2, ItemField::Price, "300").unwrap();
        let item = circle.array("items").unwrap()[2]
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(item["name"], "旧形式");
        assert_eq!(item["price"], 300);
    }

    #[test]
    fn invalid_item_edits_are_rejected_and_change_nothing() {
        let mut circle = circle_with_items();
        let before = circle.clone();
        assert!(circle.set_item_field(0, ItemField::Name, "   ").is_err());
        assert!(circle.set_item_field(0, ItemField::Price, "12.5").is_err());
        assert!(circle.set_item_field(0, ItemField::Price, "abc").is_err());
        assert!(circle.set_item_field(0, ItemField::Price, "-1").is_err());
        assert!(circle.set_item_field(9, ItemField::Name, "x").is_err());
        assert_eq!(circle, before);
        assert!(
            Circle::from(Record::new())
                .set_item_field(0, ItemField::Name, "x")
                .is_err()
        );
    }

    #[test]
    fn items_reorder_keeping_every_item_intact() {
        let mut circle = circle_with_items();
        let originals = circle.array("items").unwrap().clone();
        circle.move_item(0, 2).unwrap();
        assert_eq!(item_names(&circle), ["既刊", "旧形式", "新刊"]);
        circle.move_item(2, 0).unwrap();
        assert_eq!(item_names(&circle), ["新刊", "既刊", "旧形式"]);
        assert_eq!(circle.array("items").unwrap(), &originals, "往復で元に戻る");
        circle.move_item(1, 1).unwrap();
        assert_eq!(circle.array("items").unwrap(), &originals);
        // 動かした項目の購入状態・画像は一緒に動く。
        circle.move_item(0, 1).unwrap();
        let moved = &circle.array("items").unwrap()[1];
        assert_eq!(moved["checked"], 2);
        assert_eq!(moved["image"], "items/a.png");
        assert!(circle.move_item(0, 3).is_err());
        assert!(circle.move_item(3, 0).is_err());
        assert!(Circle::from(Record::new()).move_item(0, 0).is_err());
    }

    #[test]
    fn rejects_malformed_documents() {
        assert!(EventDocument::from_value(json!([])).is_err());
        assert!(EventDocument::from_value(json!({"circles": {}})).is_err());
        assert!(EventDocument::from_value(json!({"circles": [1]})).is_err());
        assert!(EventDocument::from_value(json!({"event": []})).is_err());
    }

    #[test]
    fn missing_sections_are_not_invented_on_write() {
        let document = EventDocument::from_value(json!({"event": {"name": "x"}})).unwrap();
        assert_eq!(document.to_value(), json!({"event": {"name": "x"}}));
        let crlf = document.to_bytes(JsonStyle {
            line_ending: LineEnding::CrLf,
            trailing_newline: false,
        });
        assert!(String::from_utf8(crlf).unwrap().contains("\r\n"));
    }
}
