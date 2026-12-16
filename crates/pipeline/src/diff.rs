//! 受信した単一イベントと PC 側の現在の内容の差分（反映前プレビュー用）。
//!
//! 端末アプリの `shopping-app/lib/single-event-sync.ts`（`buildSingleEventSyncDiff`・
//! `singleEventSyncImageRefs`・`stableSourceIdentityKeys`）と同じ規則で数える。端末と PC で
//! 同じイベントの差分件数が食い違わないよう、判定の細部（NFKC 正規化・重複キーの扱い・
//! `?? ` の既定値・数値の JSON 表現）も写している。
use eap_core::archive_path::safe_archive_path;
use eap_store::file_info::sha256_file;
use indexmap::IndexMap;
use serde_json::{Map, Value};
use std::{collections::HashSet, path::Path};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}
impl Changes {
    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }
}

/// 反映すると何が変わるか。見出しごとの文字列は、そのまま画面に出せる。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncDiff {
    pub metadata: Vec<String>,
    pub circles: Changes,
    pub items: Changes,
    pub purchase: Vec<String>,
    pub map_pins: Vec<String>,
    pub images: Changes,
}
impl SyncDiff {
    pub fn is_empty(&self) -> bool {
        self.metadata.is_empty()
            && self.circles.is_empty()
            && self.items.is_empty()
            && self.purchase.is_empty()
            && self.map_pins.is_empty()
            && self.images.is_empty()
    }
    pub fn total(&self) -> usize {
        self.metadata.len()
            + self.purchase.len()
            + self.map_pins.len()
            + [&self.circles, &self.items, &self.images]
                .iter()
                .map(|c| c.added.len() + c.changed.len() + c.removed.len())
                .sum::<usize>()
    }
}

/// 画像参照（`singleEventSyncImageRefs`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub key: String,
    pub label: String,
    pub path: String,
}

// ---- JavaScript の挙動の写し ----

fn is_js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}
fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}
/// `JSON.stringify` / `String(number)` と同じ数値表記（整数値の小数は整数で書く）。
fn js_number(n: &serde_json::Number) -> String {
    match n.as_f64() {
        Some(f) if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e21 => format!("{f:.0}"),
        Some(f) => format!("{f}"),
        None => n.to_string(),
    }
}
/// `String(value)`。`null` は "null"、未定義は呼び出し側で扱う。
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number(n),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    js_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}
/// `String(value ?? "")`。
fn text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(v) => js_string(v),
    }
}
/// `String(value ?? fallback)`。
fn text_or(v: Option<&Value>, fallback: &str) -> String {
    match v {
        None | Some(Value::Null) => fallback.to_owned(),
        Some(v) => js_string(v),
    }
}
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}
fn present(v: Option<&Value>) -> bool {
    !matches!(v, None | Some(Value::Null))
}
/// `value ?? fallback` を値として返す。
fn nullish(v: Option<&Value>, fallback: Value) -> Value {
    match v {
        None | Some(Value::Null) => fallback,
        Some(v) => v.clone(),
    }
}
/// 端末の `canonical()`。キー順に依存せず、未定義は "<undefined>"。
fn canonical(v: Option<&Value>) -> String {
    match v {
        None => "<undefined>".into(),
        Some(Value::Array(a)) => format!(
            "[{}]",
            a.iter()
                .map(|x| canonical(Some(x)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Some(Value::Object(o)) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            format!(
                "{{{}}}",
                keys.iter()
                    .map(|k| format!(
                        "{}:{}",
                        Value::String((*k).clone()),
                        canonical(o.get(k.as_str()))
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        Some(Value::Number(n)) => js_number(n),
        Some(v) => v.to_string(),
    }
}
fn canonical_value(v: &Value) -> String {
    canonical(Some(v))
}

/// `normalizeIdentity`: NFKC・前後の空白除去・小文字化・空白の連続を 1 つへ。
fn normalize_identity(v: Option<&Value>) -> String {
    let lowered = js_trim(&text(v).nfkc().collect::<String>()).to_lowercase();
    let mut out = String::with_capacity(lowered.len());
    let mut in_space = false;
    for c in lowered.chars() {
        if is_js_space(c) {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out
}
/// `normalizeLookupKey`: NFKC・前後の空白除去・小文字化・空白をすべて除く。
fn normalize_lookup_key(s: &str) -> String {
    js_trim(&s.nfkc().collect::<String>())
        .to_lowercase()
        .chars()
        .filter(|c| !is_js_space(*c))
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Circle,
    Item,
}
/// `stableSourceIdentityKeys`: 行が持つ明示的な ID（`キー名:正規化値`）。
fn source_keys(row: &Value, kind: Kind) -> Vec<String> {
    let Some(record) = row.as_object() else {
        return Vec::new();
    };
    let kind_keys: &[&str] = match kind {
        Kind::Circle => &["circle_id", "circle_uid", "circle_uuid"],
        Kind::Item => &["item_id", "item_uid", "item_uuid", "product_id"],
    };
    let mut out: Vec<String> = Vec::new();
    for key in kind_keys.iter().chain(&[
        "source_id",
        "source_uid",
        "external_id",
        "stable_uid",
        "uuid",
        "uid",
        "id",
    ]) {
        let Some(candidate @ (Value::String(_) | Value::Number(_))) = record.get(*key) else {
            continue;
        };
        let normalized = normalize_lookup_key(&js_string(candidate));
        if !normalized.is_empty() {
            let entry = format!("{key}:{normalized}");
            if !out.contains(&entry) {
                out.push(entry);
            }
        }
    }
    out
}
fn circle_identity(circle: &Value) -> String {
    if let Some(first) = source_keys(circle, Kind::Circle).first() {
        return format!("source:{first}");
    }
    format!(
        "{}\u{1f}{}\u{1f}{}",
        normalize_identity(circle.get("space")),
        normalize_identity(circle.get("name")),
        normalize_identity(circle.get("penname"))
    )
}
fn item_key(item: &Value) -> String {
    if let Some(first) = source_keys(item, Kind::Item).first() {
        return format!("source:{first}");
    }
    let kind = match item.get("type") {
        None | Some(Value::Null) => item.get("genre"),
        other => other,
    };
    format!(
        "fallback:{}\u{1f}{}",
        normalize_identity(item.get("name")),
        normalize_identity(kind)
    )
}
fn circle_label(circle: &Value) -> String {
    let parts: Vec<String> = ["hall", "space"]
        .iter()
        .filter(|k| truthy(circle.get(**k)))
        .map(|k| text(circle.get(*k)))
        .collect();
    let name = text_or(circle.get("name"), "(名称なし)");
    if parts.is_empty() {
        name
    } else {
        format!("{} {name}", parts.join(" "))
    }
}
fn item_name(item: &Value) -> String {
    text_or(item.get("name"), "(名称なし)")
}

/// `uniqueRows`: キーが重複する行はどちらの側でも対応付けない。
struct Unique<'a> {
    by_key: IndexMap<String, &'a Value>,
    duplicates: HashSet<String>,
}
fn unique_rows<'a>(rows: &'a [Value], key_of: impl Fn(&Value) -> String) -> Unique<'a> {
    let mut by_key: IndexMap<String, &'a Value> = IndexMap::new();
    let mut duplicates = HashSet::new();
    for row in rows {
        let key = key_of(row);
        if key.is_empty() || by_key.contains_key(&key) {
            if !key.is_empty() {
                duplicates.insert(key);
            }
            continue;
        }
        by_key.insert(key, row);
    }
    for key in &duplicates {
        by_key.shift_remove(key);
    }
    Unique { by_key, duplicates }
}
fn field<'a>(e: Option<&'a Value>, k: &str) -> Option<&'a Value> {
    e.and_then(|e| e.get(k))
}
fn array(v: Option<&Value>) -> &[Value] {
    v.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}
fn circles_of(data: &Value) -> &[Value] {
    array(data.get("circles"))
}
fn basic_fields(circle: &Value) -> Value {
    let mut rest = circle.as_object().cloned().unwrap_or_default();
    for key in [
        "checked",
        "pin_x",
        "pin_y",
        "map_number",
        "circle_cut_filename",
        "items",
        "item_images",
    ] {
        rest.shift_remove(key);
    }
    Value::Object(rest)
}
fn without_checked(item: &Value) -> Value {
    let mut rest = item.as_object().cloned().unwrap_or_default();
    rest.shift_remove("checked");
    Value::Object(rest)
}
fn has_pin(circle: &Value) -> bool {
    ["pin_x", "pin_y", "map_number"]
        .iter()
        .any(|k| present(circle.get(*k)))
}
/// `Number(value ?? 1)` の表記（マップ番号）。
fn map_number_text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "1".into(),
        Some(Value::Number(n)) => js_number(n),
        Some(Value::Bool(b)) => if *b { "1" } else { "0" }.into(),
        Some(Value::String(s)) => {
            let t = js_trim(s);
            if t.is_empty() {
                "0".into()
            } else {
                t.parse::<f64>()
                    .ok()
                    .filter(|f| f.is_finite())
                    .and_then(serde_json::Number::from_f64)
                    .map_or_else(|| "NaN".into(), |n| js_number(&n))
            }
        }
        Some(_) => "NaN".into(),
    }
}

/// `singleEventSyncImageRefs`: ZIP が持つ画像の参照（キーは端末と同じ）。
pub fn image_refs(data: &Value) -> Vec<ImageRef> {
    let mut refs = Vec::new();
    let event = data.get("event");
    let get = |key: &str| event.and_then(|e| e.get(key));
    let event_image = match get("event_image_filename") {
        None | Some(Value::Null) => get("event_image"),
        other => other,
    };
    if truthy(event_image) {
        refs.push(ImageRef {
            key: "event-image".into(),
            label: "イベント画像".into(),
            path: text(event_image),
        });
    }
    for map in array(get("maps")) {
        if truthy(map.get("filename")) {
            let number = map_number_text(map.get("map_number"));
            refs.push(ImageRef {
                key: format!("map:{number}"),
                label: format!("マップ{number}"),
                path: text(map.get("filename")),
            });
        }
    }
    for circle in circles_of(data) {
        let id = circle_identity(circle);
        let label = circle_label(circle);
        if truthy(circle.get("circle_cut_filename")) {
            refs.push(ImageRef {
                key: format!("cut:{id}"),
                label: format!("{label} サークルカット"),
                path: text(circle.get("circle_cut_filename")),
            });
        }
        for (index, image) in array(circle.get("item_images")).iter().enumerate() {
            if truthy(image.get("path")) {
                refs.push(ImageRef {
                    key: format!("item-image:{id}:{index}"),
                    label: format!("{label} 頒布物画像{}", index + 1),
                    path: text(image.get("path")),
                });
            }
        }
        for item in array(circle.get("items")) {
            if let Some(Value::String(path)) = item.get("image")
                && !path.is_empty()
            {
                refs.push(ImageRef {
                    key: format!("item-image-ref:{id}:{}", item_key(item)),
                    label: format!("{label} / {} 画像", text_or(item.get("name"), "頒布物")),
                    path: path.clone(),
                });
            }
        }
    }
    refs
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// 画像の中身の指紋（SHA-256）。安全な相対パスの通常ファイルだけ読み、無ければ `None`。
/// `None` のときは、端末と同じくファイル名の比較に落とす。
fn fingerprint(dir: &Path, path: &str) -> Option<String> {
    let relative = safe_archive_path(path).ok()?;
    let file = dir.join(relative);
    let meta = std::fs::symlink_metadata(&file).ok()?;
    (meta.is_file() && !meta.is_symlink())
        .then(|| sha256_file(&file).ok())
        .flatten()
}

fn metadata_without_volatile(data: &Value) -> Value {
    let mut rest: Map<String, Value> = data
        .get("metadata")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for key in [
        "generated_at",
        "format_version",
        "total_circles",
        "export_type",
        "source",
        "purchase_results",
    ] {
        rest.shift_remove(key);
    }
    Value::Object(rest)
}

/// `buildSingleEventSyncDiff` の移植。`local_dir`・`incoming_dir` は各 `event.json` のある
/// フォルダー（画像の中身を比べる）。どちらも画像が読めなければファイル名で比べる。
pub fn build(local: &Value, local_dir: &Path, incoming: &Value, incoming_dir: &Path) -> SyncDiff {
    let mut diff = SyncDiff::default();
    let (le, ie) = (local.get("event"), incoming.get("event"));
    let plain = |label: &str, key: &str| (label.to_owned(), field(le, key), field(ie, key));
    // `?? null` / `?? false` が付く項目は、未設定と null・既定値を同じ扱いにする。
    let defaulted = |label: &str, key: &str, default: Value| {
        (
            label.to_owned(),
            Some(nullish(field(le, key), default.clone())),
            Some(nullish(field(ie, key), default)),
        )
    };
    let mut fields: Vec<(String, Option<Value>, Option<Value>)> = Vec::new();
    for (label, key) in [("イベント名", "name"), ("URL", "url")] {
        let (l, a, b) = plain(label, key);
        fields.push((l, a.cloned(), b.cloned()));
    }
    fields.push(defaulted("開催日", "date", Value::Null));
    fields.push(defaulted("会場", "venue", Value::Null));
    fields.push(defaulted("主催", "organizer", Value::Null));
    fields.push(defaulted("メモ", "memo", Value::Null));
    fields.push(defaulted("完了状態", "completed", Value::Bool(false)));
    fields.push(defaulted("買い物開始", "shopping_started_at", Value::Null));
    fields.push(defaulted("買い物終了", "shopping_ended_at", Value::Null));
    for (label, a, b) in fields {
        if canonical(a.as_ref()) != canonical(b.as_ref()) {
            diff.metadata.push(label);
        }
    }
    if canonical_value(&metadata_without_volatile(local))
        != canonical_value(&metadata_without_volatile(incoming))
    {
        diff.metadata.push("イベント補足メタデータ".into());
    }
    let calibration = |e: Option<&Value>| {
        canonical_value(&nullish(
            field(e, "map_calibration_points"),
            Value::Array(Vec::new()),
        ))
    };
    if calibration(le) != calibration(ie) {
        diff.map_pins.push("マップ校正点".into());
    }

    let local_circles = circles_of(local);
    let incoming_circles = circles_of(incoming);
    let local_index = unique_rows(local_circles, circle_identity);
    let incoming_index = unique_rows(incoming_circles, circle_identity);
    for circle in incoming_circles {
        let key = circle_identity(circle);
        let before = local_index.by_key.get(&key).copied();
        let Some(before) = before.filter(|_| {
            !key.is_empty()
                && !local_index.duplicates.contains(&key)
                && !incoming_index.duplicates.contains(&key)
        }) else {
            let label = circle_label(circle);
            diff.circles.added.push(label.clone());
            if let Some(checked) = circle.get("checked") {
                diff.purchase.push(format!(
                    "{label}: 新規サークルの購入状態 ({})",
                    js_string(checked)
                ));
            }
            if has_pin(circle) {
                diff.map_pins.push(format!("{label}: 追加ピン"));
            }
            for item in array(circle.get("items")) {
                let item_label = format!("{label} / {}", item_name(item));
                diff.items.added.push(item_label.clone());
                if let Some(checked) = item.get("checked") {
                    diff.purchase.push(format!(
                        "{item_label}: 追加購入状態 ({})",
                        js_string(checked)
                    ));
                }
            }
            continue;
        };
        let label = circle_label(circle);
        if canonical_value(&basic_fields(before)) != canonical_value(&basic_fields(circle)) {
            diff.circles.changed.push(label.clone());
        }
        let checked = |c: &Value| canonical_value(&nullish(c.get("checked"), Value::from(0)));
        if checked(before) != checked(circle) {
            diff.purchase.push(format!("{label}: サークル購入状態"));
        }
        let pin = |c: &Value| {
            canonical_value(&Value::Array(
                ["pin_x", "pin_y", "map_number"]
                    .iter()
                    .map(|k| nullish(c.get(*k), Value::Null))
                    .collect(),
            ))
        };
        if pin(before) != pin(circle) {
            diff.map_pins.push(label.clone());
        }
        let old_items = array(before.get("items"));
        let new_items = array(circle.get("items"));
        let old_index = unique_rows(old_items, item_key);
        let new_index = unique_rows(new_items, item_key);
        for item in new_items {
            let key = item_key(item);
            let old = old_index.by_key.get(&key).copied().filter(|_| {
                !key.is_empty()
                    && !old_index.duplicates.contains(&key)
                    && !new_index.duplicates.contains(&key)
            });
            let item_label = format!("{label} / {}", item_name(item));
            let Some(old) = old else {
                diff.items.added.push(item_label.clone());
                if let Some(checked) = item.get("checked") {
                    diff.purchase.push(format!(
                        "{item_label}: 追加購入状態 ({})",
                        js_string(checked)
                    ));
                }
                continue;
            };
            if canonical_value(&without_checked(old)) != canonical_value(&without_checked(item)) {
                diff.items.changed.push(item_label.clone());
            }
            if checked(old) != checked(item) {
                diff.purchase.push(format!("{item_label}: 購入状態"));
            }
        }
        for (key, item) in &old_index.by_key {
            if !new_index.by_key.contains_key(key) || new_index.duplicates.contains(key) {
                diff.items
                    .removed
                    .push(format!("{} / {}", circle_label(before), item_name(item)));
            }
        }
    }
    for circle in local_circles {
        let key = circle_identity(circle);
        if key.is_empty()
            || local_index.duplicates.contains(&key)
            || !incoming_index.by_key.contains_key(&key)
            || incoming_index.duplicates.contains(&key)
        {
            let label = circle_label(circle);
            diff.circles.removed.push(label.clone());
            if has_pin(circle) {
                diff.map_pins.push(format!("{label}: 削除ピン"));
            }
            for item in array(circle.get("items")) {
                diff.items
                    .removed
                    .push(format!("{label} / {}", item_name(item)));
            }
        }
    }

    let to_map = |refs: Vec<ImageRef>| {
        let mut map: IndexMap<String, ImageRef> = IndexMap::new();
        for image in refs {
            map.insert(image.key.clone(), image);
        }
        map
    };
    let local_images = to_map(image_refs(local));
    let incoming_images = to_map(image_refs(incoming));
    for (key, image) in &incoming_images {
        let Some(before) = local_images.get(key) else {
            diff.images.added.push(image.label.clone());
            continue;
        };
        let changed = match (
            fingerprint(local_dir, &before.path),
            fingerprint(incoming_dir, &image.path),
        ) {
            (Some(a), Some(b)) => a != b,
            (Some(_), None) => {
                diff.images.removed.push(image.label.clone());
                continue;
            }
            (None, Some(_)) => {
                diff.images.added.push(image.label.clone());
                continue;
            }
            (None, None) => file_name(&before.path) != file_name(&image.path),
        };
        if changed {
            diff.images.changed.push(image.label.clone());
        }
    }
    for (key, image) in &local_images {
        if !incoming_images.contains_key(key) {
            diff.images.removed.push(image.label.clone());
        }
    }
    diff
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    /// `shopping-app/lib/single-event-sync.test.ts` の `local` / `incoming` と同じ内容。
    fn local() -> Value {
        json!({
            "event": {"name": "Event", "url": "https://example.test", "date": "2026-10-31",
                      "maps": [{"map_number": 1, "filename": "map.png"}]},
            "metadata": {"generated_at": "mobile export time", "format_version": "1.0",
                         "total_circles": 2, "export_type": "result", "source": "mobile",
                         "purchase_results": {"bought": 1}, "user_note": "same"},
            "circles": [
                {"name": "Circle A", "space": "A-01", "checked": 0, "pin_x": 0.1, "pin_y": 0.2,
                 "map_number": 1,
                 "items": [{"name": "Book", "price": 500, "checked": 0, "image": "book-cover.jpg"}],
                 "item_images": [{"path": "book.jpg", "source": "catalog"}]},
                {"name": "Circle Gone", "space": "C-09", "items": [{"name": "Old book"}]}
            ]
        })
    }
    fn incoming() -> Value {
        json!({
            "event": {"name": "Event Updated", "url": "https://example.test", "date": "2026-10-31",
                      "maps": [{"map_number": 1, "filename": "map.png"}],
                      "map_calibration_points": [{"x": 0.1, "y": 0.2}]},
            "metadata": {"generated_at": "desktop export time", "format_version": "2.0",
                         "total_circles": 3, "export_type": "sync", "source": "desktop",
                         "purchase_results": {"bought": 20}, "user_note": "same"},
            "circles": [
                {"name": "Circle A", "space": "A-01", "checked": 1, "pin_x": 0.3, "pin_y": 0.2,
                 "map_number": 1,
                 "items": [{"name": "Book", "price": 600, "checked": 1, "image": "book-cover.jpg"},
                           {"name": "New book", "checked": 0}],
                 "item_images": [{"path": "book.jpg", "source": "catalog"}]},
                {"name": "Circle B", "space": "B-01", "items": [{"name": "B book"}]}
            ]
        })
    }

    #[test]
    fn counts_match_the_mobile_contract() {
        let dirs = tempfile::tempdir().unwrap();
        let (a, b) = (dirs.path().join("a"), dirs.path().join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        // 端末のテストと同じく、頒布物画像だけ中身が違う（ファイル名は同じ）。
        fs::write(a.join("book.jpg"), b"old").unwrap();
        fs::write(b.join("book.jpg"), b"new").unwrap();
        let diff = build(&local(), &a, &incoming(), &b);
        assert_eq!(diff.metadata, ["イベント名"]);
        assert_eq!(diff.circles.added, ["B-01 Circle B"]);
        assert_eq!(diff.circles.removed, ["C-09 Circle Gone"]);
        assert!(diff.circles.changed.is_empty());
        assert_eq!(diff.items.added.len(), 2);
        assert_eq!(diff.items.changed, ["A-01 Circle A / Book"]);
        assert_eq!(diff.items.removed, ["C-09 Circle Gone / Old book"]);
        assert_eq!(diff.purchase.len(), 3);
        assert_eq!(diff.map_pins.len(), 2);
        assert_eq!(diff.images.changed, ["A-01 Circle A 頒布物画像1"]);
        assert!(diff.images.added.is_empty() && diff.images.removed.is_empty());
        assert!(!diff.is_empty());
        assert_eq!(diff.total(), 13);
    }

    #[test]
    fn a_missing_asset_is_reported_even_when_its_reference_is_unchanged()
    -> Result<(), std::io::Error> {
        let local_dir = tempfile::tempdir()?;
        let incoming_dir = tempfile::tempdir()?;
        fs::write(local_dir.path().join("map.png"), b"map image")?;
        let document = local();
        let diff = build(&document, local_dir.path(), &document, incoming_dir.path());
        assert_eq!(diff.images.removed.len(), 1);
        assert!(diff.images.added.is_empty() && diff.images.changed.is_empty());
        let reverse = build(&document, incoming_dir.path(), &document, local_dir.path());
        assert_eq!(reverse.images.added, diff.images.removed);
        Ok(())
    }

    #[test]
    fn user_metadata_edit_is_reported_but_volatile_fields_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let mut edited = incoming();
        assert!(
            !build(&local(), dir.path(), &edited, dir.path())
                .metadata
                .contains(&"イベント補足メタデータ".to_owned())
        );
        edited["metadata"]["user_note"] = json!("desktop edited");
        assert!(
            build(&local(), dir.path(), &edited, dir.path())
                .metadata
                .contains(&"イベント補足メタデータ".to_owned())
        );
    }

    #[test]
    fn identical_events_have_no_diff_even_if_key_order_and_number_form_differ() {
        let dir = tempfile::tempdir().unwrap();
        let a = json!({"event": {"name": "E", "completed": null}, "circles": [
            {"name": "A", "space": "1", "checked": 1, "pin_x": 1.0, "items": [{"name": "x", "price": 100}]}]});
        let b = json!({"circles": [
            {"items": [{"price": 100.0, "name": "x"}], "pin_x": 1, "checked": 1, "space": "1", "name": "A"}],
            "event": {"completed": false, "name": "E"}});
        assert_eq!(
            build(&a, dir.path(), &b, dir.path()),
            SyncDiff::default(),
            "完了状態は null と false を同じに扱う"
        );
    }

    #[test]
    fn circle_identity_uses_source_id_then_nfkc_space_name_penname() {
        // 全角英数・大文字小文字・空白の違いは同じサークル。
        let by_name = json!({"space": "Ａ-０１", "name": " Circle   A ", "penname": "Pen"});
        let same = json!({"space": "a-01", "name": "circle a", "penname": "pen"});
        assert_eq!(circle_identity(&by_name), circle_identity(&same));
        // 明示的な ID があれば、名前が変わっても同じサークル。
        let id_a = json!({"circle_id": "X 1", "name": "旧名"});
        let id_b = json!({"circle_id": "x1", "name": "新名"});
        assert_eq!(circle_identity(&id_a), circle_identity(&id_b));
        assert!(circle_identity(&id_a).starts_with("source:circle_id:x1"));
        // item は product_id も見る。type が無ければ genre。
        assert_eq!(
            item_key(&json!({"product_id": 7})),
            "source:product_id:7".to_owned()
        );
        assert_eq!(
            item_key(&json!({"name": "本", "genre": "漫画"})),
            item_key(&json!({"name": "本", "type": "漫画"}))
        );
    }

    #[test]
    fn duplicate_keys_are_never_matched() {
        let dir = tempfile::tempdir().unwrap();
        let dup = json!({"event": {"name": "E"}, "circles": [
            {"name": "A", "space": "1", "items": []}, {"name": "A", "space": "1", "items": []}]});
        let one =
            json!({"event": {"name": "E"}, "circles": [{"name": "A", "space": "1", "items": []}]});
        let diff = build(&dup, dir.path(), &one, dir.path());
        // 重複側があるので、誤って「変更なし」にせず追加と削除で報告する。
        assert_eq!(diff.circles.added.len(), 1);
        assert_eq!(diff.circles.removed.len(), 2);
    }

    #[test]
    fn image_refs_use_the_mobile_keys() {
        let refs = image_refs(&incoming());
        let keys: Vec<_> = refs.iter().map(|r| r.key.as_str()).collect();
        assert!(keys.contains(&"map:1"));
        assert!(
            keys.iter()
                .any(|k| k.starts_with("item-image:source:") || k.starts_with("item-image:a-01"))
        );
        assert!(keys.iter().any(|k| k.starts_with("item-image-ref:")));
        let data = json!({"event": {"event_image": "event_image/e.png",
            "maps": [{"filename": "m.png", "map_number": "2"}]}, "circles": []});
        let refs = image_refs(&data);
        assert_eq!(refs[0].key, "event-image");
        assert_eq!(refs[1].key, "map:2");
        assert_eq!(refs[1].label, "マップ2");
    }

    #[test]
    fn unsafe_image_path_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("secret.txt");
        fs::write(&secret, b"x").unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        assert!(fingerprint(&sub, "../secret.txt").is_none());
        assert!(fingerprint(&sub, secret.to_str().unwrap()).is_none());
        assert!(fingerprint(&sub, "missing.png").is_none());
        fs::write(sub.join("ok.png"), b"x").unwrap();
        assert!(fingerprint(&sub, "ok.png").is_some());
    }
}
